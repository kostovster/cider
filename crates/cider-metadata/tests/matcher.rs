#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::base_url::BaseUrl;
use cider_core::{MbId, MusicRef, ReleaseType, TmdbId};
use cider_http::test_util;
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_metadata::matcher::{
    CONFIDENT_MARGIN, CONFIDENT_THRESHOLD, Candidate, CandidateFacts, FolderAlbum, MatchVerdict,
    MusicNames, REVIEW_FLOOR, SIBLING_RANK_PENALTY, decide, match_movie, match_music,
    music_title_score, title_score,
};
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};

const TMDB_ID: i64 = 550;
const FIGHT_CLUB: &str = "Fight Club";
const ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";
const SIBLING_RG_MBID: &str = "1b022e01-4da6-387b-8658-8678046e4cef";
const LISTED_YEAR: u16 = 2010;
const CAMO_AND_KROOKED_MBID: &str = "83928527-eeb1-4625-98df-0cfbcc5c07ec";
const AYAH_MARAR_MBID: &str = "3813a063-9d78-435e-afde-e996053dcc65";
const CROSS_THE_LINE_RG_MBID: &str = "7c64d89e-69c5-467a-9722-b8c6d4600dd2";
const POCKETBOOKS_MBID: &str = "9d84c2f2-9389-4b3b-801a-1c71a9403f36";
const POCKETBOOKS_RG_MBID: &str = "3e38fea7-4aa9-4932-b084-e021037d865e";
const NU_LOGIC_MBID: &str = "b151a313-e18e-42b3-a64f-0962e9a03a20";
const MORNING_LIGHT_RG_MBID: &str = "7ec509b2-e5a6-4f26-9a5a-09e08a5881d3";
const TRENTEMOLLER_MBID: &str = "95e9aba6-f85c-48a0-9ec9-395d4f0e3875";
const MEMORIA_RG_MBID: &str = "1d482f9b-bf25-43a2-b403-1f357c4875d6";
const WILL_CLARKE_MBID: &str = "8998dddc-55bb-47da-a709-08c7d46ff036";
const TURN_IT_UP_RG_MBID: &str = "dbb8eb62-553c-4c5a-9133-5a301816adbb";
const ANASSA_RG_MBID: &str = "bdcdf1bc-b979-4489-8aa2-e01200ba358d";
const BILLA_QAUSE_MBID: &str = "a6c6350d-8502-4488-acd2-7695710e783b";
const DRIPS_ZACHEER_MBID: &str = "c451b649-9889-417b-a40b-4e1a107b78ff";
const MODERATOR_MBID: &str = "ca021a3e-be81-499b-b225-3c77cf944aea";
const MONONOME_MBID: &str = "02a2123f-b901-4bed-9b33-ee114ed79018";
const AMAZING_RG_MBID: &str = "53ba962d-e7f2-458a-a7fe-af3d9ae510ed";
const VOLTAGE_MBID: &str = "cabad801-2306-46e0-a01d-dc1fd030f1d9";
const SHY_FX_MBID: &str = "ee459bd7-9768-4cc2-9452-a09700c4aeaa";
const AGENT_SASCO_MBID: &str = "d87266e4-8b02-4cf4-90b6-1725a9e7b4a2";
const LTJ_BUKEM_MBID: &str = "28c1b7b7-355a-48b1-b2c4-75b8eb8080ef";
const PRODUCER_01_RG_MBID: &str = "6f9a3567-4d62-3514-adfd-46eeaaaba180";
const PRODUCER_05_RG_MBID: &str = "e0cce74f-abcc-343b-9390-1673e4d57ce7";
const SAER_MBID: &str = "19a2f063-0d33-4be5-97c1-d855a50d74c9";
const START_A_FIRE_RG_MBID: &str = "0d21c374-c7ea-462f-9c4c-29ec01a7bd12";
const GRAMATIK_MBID: &str = "9b62a8a3-fcd5-4b51-a970-0f08a440ed6d";
const WATER_4_THE_SOUL_RG_MBID: &str = "41339d38-1a6b-474e-b5e5-359798551c34";
const WATER_4_THE_SOUL_II_RG_MBID: &str = "860c6277-2d8f-408e-a138-27f0f6ad990a";
const THE_AGE_OF_REASON_RG_MBID: &str = "bfbb4109-0f2e-40df-960d-ee3806267359";
const VARIOUS_ARTISTS_MBID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
const SELECTED_LABEL_WORKS_4_RG_MBID: &str = "e32fc42a-37f0-4856-86d2-db10081bc00f";
const SELECTED_WORKS_5_RG_MBID: &str = "7f056d36-562d-4dc3-85cd-f92fc97d73b4";
const ALLIGATORZ_MBID: &str = "816b7b52-7271-4e42-9efa-094746eb17dd";
const CHOO_CHOO_RG_MBID: &str = "85b0b917-b725-47ed-a0ba-4a91b588f668";
const JALAPENO_FUNK_11_RG_MBID: &str = "9695d7b4-6ecd-470c-ada3-2bb5e3138fe1";
const JALAPENO_FUNK_11_FOLDER: &str = "Jalapeno Funk Vol 11";
const JALAPENO_FUNK_11: &str = "Jalapeno Funk, Volume 11";
const HOMESTUCK_MBID: &str = "1833f4a3-5f2a-4f40-b628-d3028edb9381";
const HOMESTUCK_11_RG_MBID: &str = "75d8557a-9ce0-4ac2-a775-efeac668315d";
const MONTY_LUKE_MBID: &str = "30719369-b867-451e-b600-e6f5e532a05f";
const TASHO_MBID: &str = "ebe71da3-55a8-4371-8721-ae5b1d3e2c9f";
const REWINDS_003_RG_MBID: &str = "73e59c0b-9af3-4dbe-90d7-966bf36d7596";
const DEXTER_AND_THE_MOONROCKS_MBID: &str = "38ed4923-005f-4ba0-baf7-749269dfea29";
const PARANOID_RG_MBID: &str = "1d08ae9f-6815-43e4-a007-7dc86e7b9721";
const SIBLING_RELEASE_MBID: &str = "f5093c06-23e3-404f-aeaa-40f72885ee3a";
const KID_A_RELEASE_MBID: &str = "6a2d8a4b-3c1e-4f5a-9b7c-2d4e6f8a0b1c";
const JALAPENO_RELEASE_MBID: &str = "0f5e4c3a-8a1b-4c2d-9e3f-1a2b3c4d5e6f";
const UA: &str = "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";
const IMAGE_BASE: &str = "https://img.test/";

fn tmdb(value: i64) -> TmdbId {
    TmdbId::try_from(value).expect("fixture tmdb id")
}

fn music_facts(
    credit: &str,
    release_type: ReleaseType,
    artist_agrees: bool,
    title_agrees: bool,
) -> CandidateFacts {
    CandidateFacts {
        credit: Some(credit.to_owned()),
        release_type: Some(release_type),
        artist_agrees: Some(artist_agrees),
        title_agrees,
        folder_named: true,
    }
}

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("fixture mbid")
}

fn folder(artist: &str, album: &str, year: Option<u16>, tagged: Option<&str>) -> MusicNames {
    MusicNames {
        folder: Some(FolderAlbum {
            artist: artist.to_owned(),
            album: album.to_owned(),
            year,
        }),
        release_groups: tagged.map(mbid).into_iter().collect(),
        ..MusicNames::default()
    }
}

// A movie candidate carrying an explicit `title_score` and `year`, so the verdict predicates can be exercised without going through the scorer.
fn scored(id: i64, score: f64, year: Option<u16>) -> Candidate<TmdbId> {
    Candidate {
        id: tmdb(id),
        title: FIGHT_CLUB.to_owned(),
        year,
        poster_url: None,
        title_score: score,
        numbers_agree: true,
        facts: CandidateFacts::titled(score),
    }
}

#[test]
fn score_exactly_at_threshold_is_confident() {
    // CONFIDENT_THRESHOLD (0.92) is inclusive — the predicate is
    // `top.title_score >= CONFIDENT_THRESHOLD`, so a score of exactly 0.92 (sole
    // candidate, no year, so margin and year checks are vacuous) auto-adopts.
    let verdict = decide(vec![scored(TMDB_ID, 0.92, None)], None, None);
    assert!(matches!(verdict, MatchVerdict::Confident { .. }));
}

#[test]
fn score_just_below_threshold_is_needs_review() {
    let verdict = decide(vec![scored(TMDB_ID, 0.919, None)], None, None);
    assert!(matches!(verdict, MatchVerdict::NeedsReview(_)));
}

#[test]
fn runner_up_within_margin_is_needs_review_even_above_threshold() {
    let verdict = decide(
        vec![scored(TMDB_ID, 0.95, None), scored(551, 0.93, None)],
        None,
        None,
    );
    assert!(matches!(verdict, MatchVerdict::NeedsReview(_)));
}

#[test]
fn runner_up_beyond_margin_is_confident() {
    let verdict = decide(
        vec![scored(TMDB_ID, 0.98, None), scored(551, 0.90, None)],
        None,
        None,
    );
    assert!(matches!(verdict, MatchVerdict::Confident { .. }));
}

#[test]
fn all_candidates_below_review_floor_is_no_match() {
    let verdict = decide(
        vec![scored(TMDB_ID, 0.55, None), scored(551, 0.50, None)],
        None,
        None,
    );
    assert_eq!(MatchVerdict::NoMatch, verdict);
}

#[test]
fn empty_candidate_set_is_no_match() {
    assert_eq!(
        MatchVerdict::NoMatch,
        decide(Vec::<Candidate<TmdbId>>::new(), None, None)
    );
}

#[test]
fn year_mismatch_beyond_one_vetoes_a_perfect_title_score() {
    let verdict = decide(vec![scored(TMDB_ID, 1.0, Some(2005))], Some(1999), None);
    assert!(matches!(verdict, MatchVerdict::NeedsReview(_)));
}

#[test]
fn year_within_one_stays_confident() {
    let verdict = decide(vec![scored(TMDB_ID, 1.0, Some(2000))], Some(1999), None);
    assert!(matches!(verdict, MatchVerdict::Confident { .. }));
}

#[test]
fn absent_parsed_year_does_not_veto() {
    let verdict = decide(vec![scored(TMDB_ID, 1.0, Some(2005))], None, None);
    assert!(matches!(verdict, MatchVerdict::Confident { .. }));
}

#[test]
fn parsed_year_with_yearless_candidate_demotes_to_review() {
    // A parse that supplied a year cannot be
    // corroborated by a candidate that omits one, so a sole perfect-title
    // yearless candidate demotes to review rather than auto-adopting — closing
    // the asymmetric missing-year fail-open. Both-missing still passes (see
    // `absent_parsed_year_does_not_veto`).
    let verdict = decide(vec![scored(TMDB_ID, 1.0, None)], Some(1999), None);
    assert!(matches!(verdict, MatchVerdict::NeedsReview(_)));
}

#[test]
fn a_remake_whose_year_disagrees_never_blocks_the_one_whose_year_agrees() {
    for candidates in [
        vec![
            scored(TMDB_ID, 1.0, Some(1982)),
            scored(551, 1.0, Some(2011)),
        ],
        vec![
            scored(551, 1.0, Some(2011)),
            scored(TMDB_ID, 1.0, Some(1982)),
        ],
    ] {
        assert_eq!(
            MatchVerdict::Confident {
                pick: scored(TMDB_ID, 1.0, Some(1982)),
                runners_up: vec![scored(551, 1.0, Some(2011))],
            },
            decide(candidates, Some(1982), None),
            "the remake whose year agrees is confident, in either provider order",
        );
    }
}

#[test]
fn a_confident_pick_keeps_the_candidates_clearing_the_floor_as_its_runners_up() {
    assert_eq!(
        MatchVerdict::Confident {
            pick: scored(TMDB_ID, 1.0, None),
            runners_up: vec![scored(552, 0.80, None), scored(551, 0.65, None)],
        },
        decide(
            vec![
                scored(551, 0.65, None),
                scored(TMDB_ID, 1.0, None),
                scored(553, 0.40, None),
                scored(552, 0.80, None),
            ],
            None,
            None,
        ),
        "the others clearing the review floor follow the pick in rank order, the pick not \
         among them",
    );
}

#[test]
fn a_remake_whose_year_also_agrees_still_trips_the_margin() {
    let candidates = vec![
        scored(TMDB_ID, 1.0, Some(1982)),
        scored(551, 1.0, Some(1983)),
    ];
    assert_eq!(
        MatchVerdict::NeedsReview(candidates.clone()),
        decide(candidates, Some(1982), None),
        "two candidates within a year of the folder tie, so both go to review",
    );
}

#[test]
fn a_yearless_candidate_never_blocks_one_whose_year_agrees() {
    assert_eq!(
        MatchVerdict::Confident {
            pick: scored(TMDB_ID, 1.0, Some(1982)),
            runners_up: vec![scored(551, 1.0, None)],
        },
        decide(
            vec![scored(551, 1.0, None), scored(TMDB_ID, 1.0, Some(1982))],
            Some(1982),
            None,
        ),
        "the candidate whose year agrees is confident beside a yearless one",
    );
}

#[test]
fn a_higher_score_whose_year_disagrees_yields_to_one_whose_year_agrees() {
    assert_eq!(
        MatchVerdict::Confident {
            pick: scored(TMDB_ID, 0.95, Some(1982)),
            runners_up: vec![scored(551, 1.0, Some(2011))],
        },
        decide(
            vec![
                scored(551, 1.0, Some(2011)),
                scored(TMDB_ID, 0.95, Some(1982))
            ],
            Some(1982),
            None,
        ),
        "the best candidate whose year agrees is confident past a better score of another year",
    );
}

#[test]
fn no_candidate_whose_year_agrees_clearing_the_threshold_reviews_every_candidate() {
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            scored(551, 1.0, Some(2011)),
            scored(TMDB_ID, 0.90, Some(1982)),
        ]),
        decide(
            vec![
                scored(TMDB_ID, 0.90, Some(1982)),
                scored(551, 1.0, Some(2011))
            ],
            Some(1982),
            None,
        ),
        "every candidate above the floor is listed for review, best score first",
    );
}

#[test]
fn music_pair_score_is_the_weaker_of_artist_and_album() {
    // A perfect artist match with a weak album must score as the weaker (album)
    // gate, proving min() not max()/average.
    let pair = music_title_score("Radiohead", "OK Computer", "Radiohead", "Kid A");
    assert!((pair - title_score("OK Computer", "Kid A")).abs() < f64::EPSILON);
}

#[test]
fn an_artist_leading_with_a_number_is_not_the_artist_without_it() {
    let score = music_title_score("20syl", "Motifs", "Syl", "Motifs");
    assert!(
        score < CONFIDENT_THRESHOLD,
        "`20syl` and `Syl` are two artists, scored {score}",
    );
}

#[test]
fn a_title_naming_a_sibling_release_is_never_confident_for_movies_and_series() {
    for (parsed, listed) in [
        ("Toy Story 2", "Toy Story 3"),
        ("21 Jump Street", "22 Jump Street"),
        ("Halloween", "Halloween II"),
        ("ThunderCats", "ThunderCats Roar"),
        ("The Office", "The Office (US)"),
    ] {
        let score = title_score(parsed, listed);
        assert!(
            score < CONFIDENT_THRESHOLD,
            "`{parsed}` against `{listed}` scored {score}",
        );
    }
}

#[test]
fn the_artist_half_carries_no_sibling_cap() {
    // A release credited to `Calibre & DRS` in the `Calibre` folder.
    let score = music_title_score("Calibre", "Second Sun", "Calibre & DRS", "Second Sun");
    assert!(
        CONFIDENT_THRESHOLD <= score,
        "a credit extending the folder's artist still names it, scored {score}",
    );
}

fn tmdb_provider(server: &MockServer) -> TmdbProvider {
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let image = Url::parse(IMAGE_BASE).expect("image url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base, image);
    TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider builds")
}

fn tmdb_search_body() -> serde_json::Value {
    serde_json::json!({
        "page": 1,
        "results": [
            {
                "id": TMDB_ID,
                "title": FIGHT_CLUB,
                "release_date": "1999-10-15",
                "overview": "An insomniac office worker and a soap maker form an underground fight club.",
                "poster_path": "/poster.jpg"
            }
        ]
    })
}

#[tokio::test]
async fn tmdb_movie_search_yields_confident_verdict() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tmdb_search_body()))
        .mount(&server)
        .await;
    let verdict = match_movie(&tmdb_provider(&server), FIGHT_CLUB, Some(1999))
        .await
        .expect("match runs");
    let candidate = match verdict {
        MatchVerdict::Confident { pick, .. } => pick,
        other => panic!("an exact TMDB title+year match is confident, got {other:?}"),
    };
    assert_eq!(tmdb(TMDB_ID), candidate.id);
}

#[tokio::test]
async fn tmdb_empty_search_is_no_match() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "page": 1, "results": [] })),
        )
        .mount(&server)
        .await;
    let verdict = match_movie(&tmdb_provider(&server), "no such film", None)
        .await
        .expect("match runs");
    assert_eq!(MatchVerdict::NoMatch, verdict);
}

struct ListedMovie {
    id: i64,
    title: &'static str,
    release_date: &'static str,
}

async fn verdict_for_movie(title: &str, movies: &[ListedMovie]) -> MatchVerdict<TmdbId> {
    let results: Vec<serde_json::Value> = movies
        .iter()
        .map(|movie| {
            serde_json::json!({
                "id": movie.id,
                "title": movie.title,
                "release_date": movie.release_date
            })
        })
        .collect();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "page": 1, "results": results })),
        )
        .mount(&server)
        .await;
    match_movie(&tmdb_provider(&server), title, None)
        .await
        .expect("match runs")
}

#[tokio::test]
async fn a_movie_listed_only_as_its_sequel_goes_to_review() {
    let verdict = verdict_for_movie(
        "Halloween",
        &[ListedMovie {
            id: TMDB_ID,
            title: "Halloween II",
            release_date: "1981-10-30",
        }],
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![Candidate {
            id: tmdb(TMDB_ID),
            title: "Halloween II".to_owned(),
            year: Some(1981),
            poster_url: None,
            title_score: CONFIDENT_THRESHOLD - CONFIDENT_MARGIN,
            numbers_agree: true,
            facts: CandidateFacts::titled(CONFIDENT_THRESHOLD - CONFIDENT_MARGIN),
        }]),
        verdict,
        "`Halloween` against a sole `Halloween II` goes to review at the sibling cap",
    );
}

#[tokio::test]
async fn a_movie_carrying_the_folder_numbers_ranks_above_a_slightly_higher_sibling() {
    let parsed = "Toy Story 2";
    let sibling = "Toy Story 3";
    let numbered = "Toy Story 2: Buzz Lightyear to the Rescue";
    let verdict = verdict_for_movie(
        parsed,
        &[
            ListedMovie {
                id: 551,
                title: sibling,
                release_date: "2010-06-16",
            },
            ListedMovie {
                id: TMDB_ID,
                title: numbered,
                release_date: "1999-11-24",
            },
        ],
    )
    .await;
    let sibling_score = title_score(parsed, sibling);
    let numbered_score = title_score(parsed, numbered);
    assert!(
        sibling_score - SIBLING_RANK_PENALTY < numbered_score && numbered_score < sibling_score,
        "`{sibling}` scores {sibling_score}, above `{numbered}` at {numbered_score} by less than the penalty",
    );
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            Candidate {
                id: tmdb(TMDB_ID),
                title: numbered.to_owned(),
                year: Some(1999),
                poster_url: None,
                title_score: numbered_score,
                numbers_agree: true,
                facts: CandidateFacts::titled(numbered_score),
            },
            Candidate {
                id: tmdb(551),
                title: sibling.to_owned(),
                year: Some(2010),
                poster_url: None,
                title_score: sibling_score,
                numbers_agree: false,
                facts: CandidateFacts::titled(sibling_score),
            },
        ]),
        verdict,
        "the movie carrying the folder's number ranks above a slightly higher sibling",
    );
}

#[tokio::test]
async fn the_exact_sequel_is_confident_beside_its_predecessor() {
    let verdict = verdict_for_movie(
        "The Old Guard 2",
        &[
            ListedMovie {
                id: TMDB_ID,
                title: "The Old Guard 2",
                release_date: "2025-07-02",
            },
            ListedMovie {
                id: 551,
                title: "The Old Guard",
                release_date: "2020-07-10",
            },
        ],
    )
    .await;
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: tmdb(TMDB_ID),
                title: "The Old Guard 2".to_owned(),
                year: Some(2025),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: CandidateFacts::titled(1.0),
            },
            runners_up: vec![Candidate {
                id: tmdb(551),
                title: "The Old Guard".to_owned(),
                year: Some(2020),
                poster_url: None,
                title_score: 0.89,
                numbers_agree: false,
                facts: CandidateFacts::titled(0.89),
            }],
        },
        verdict,
        "the exact sequel is confident beside its predecessor",
    );
}

fn musicbrainz_provider(server: &MockServer) -> MusicBrainzProvider {
    let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("base url");
    let config = MusicBrainzConfig::new(UA.to_owned())
        .expect("config")
        .with_base_url(base);
    MusicBrainzProvider::create_with_retry(config, test_util::fast_retry(3))
        .expect("provider builds")
}

fn release_group_search_body() -> serde_json::Value {
    serde_json::json!({
        "count": 1,
        "offset": 0,
        "release-groups": [
            {
                "id": RG_MBID,
                "title": "OK Computer",
                "primary-type": "Album",
                "first-release-date": "1997-05-21",
                "artist-credit": [
                    { "name": "Radiohead", "artist": { "id": ARTIST_MBID, "name": "Radiohead" } }
                ],
                "score": 100
            }
        ]
    })
}

#[tokio::test]
async fn musicbrainz_release_group_search_yields_confident_verdict() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release_group_search_body()))
        .mount(&server)
        .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Radiohead", "OK Computer", Some(1997), None),
    )
    .await
    .expect("match runs");
    let candidate = match verdict {
        MatchVerdict::Confident { pick, .. } => pick,
        other => panic!("an exact artist+album match is confident, got {other:?}"),
    };
    assert_eq!(
        MusicRef {
            artist: mbid(ARTIST_MBID),
            release_group: mbid(RG_MBID),
        },
        candidate.id,
    );
}

#[tokio::test]
async fn musicbrainz_empty_search_is_no_match() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "count": 0, "offset": 0, "release-groups": [] }),
            ),
        )
        .mount(&server)
        .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Nobody", "Nothing", None, None),
    )
    .await
    .expect("match runs");
    assert_eq!(MatchVerdict::NoMatch, verdict);
}

fn credited_release_groups(groups: &[(&str, &str)]) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = groups
        .iter()
        .map(|(id, title)| {
            serde_json::json!({
                "id": id,
                "title": title,
                "primary-type": "Album",
                "first-release-date": format!("{LISTED_YEAR}-01-01"),
                "artist-credit": [
                    { "name": "Radiohead", "artist": { "id": ARTIST_MBID, "name": "Radiohead" } }
                ],
                "score": 100
            })
        })
        .collect();
    serde_json::json!({ "count": rows.len(), "offset": 0, "release-groups": rows })
}

async fn verdict_for_album(
    album: &str,
    year: Option<u16>,
    groups: &[(&str, &str)],
) -> MatchVerdict<MusicRef> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(credited_release_groups(groups)))
        .mount(&server)
        .await;
    match_music(
        &musicbrainz_provider(&server),
        &folder("Radiohead", album, year, None),
    )
    .await
    .expect("match runs")
}

#[tokio::test]
async fn an_album_title_extending_the_other_by_words_is_never_confident() {
    // Jaro-Winkler's prefix weighting scores `The Paranormal Remixes` against
    // `The Paranormal` 0.927, above the threshold, for a different release.
    for (album, listed) in [
        ("The Paranormal Remixes", "The Paranormal"),
        ("The Paranormal", "The Paranormal Remixes"),
    ] {
        let verdict = verdict_for_album(album, None, &[(RG_MBID, listed)]).await;
        assert!(
            matches!(verdict, MatchVerdict::NeedsReview(_)),
            "`{album}` against a sole `{listed}` goes to review, got {verdict:?}",
        );
    }
}

#[tokio::test]
async fn album_titles_carrying_different_numbers_are_never_confident() {
    for (album, listed) in [
        ("Jalapeno Funk Vol 7", "Jalapeno Funk, Vol. 8"),
        (
            "The New Gold Standard 2 Remixed (EP 2)",
            "The New Gold Standard 2 Remixed EP 1",
        ),
    ] {
        let verdict = verdict_for_album(album, None, &[(RG_MBID, listed)]).await;
        assert!(
            matches!(verdict, MatchVerdict::NeedsReview(_)),
            "`{album}` against a sole `{listed}` goes to review, got {verdict:?}",
        );
    }
}

#[tokio::test]
async fn album_titles_leading_with_different_numbers_are_never_confident() {
    for (album, listed) in [("7 Days", "8 Days"), ("21", "25")] {
        let verdict = verdict_for_album(album, None, &[(RG_MBID, listed)]).await;
        assert!(
            matches!(verdict, MatchVerdict::NeedsReview(_)),
            "`{album}` against a sole `{listed}` goes to review, got {verdict:?}",
        );
    }
}

#[tokio::test]
async fn an_exact_numeric_title_is_confident() {
    let verdict = verdict_for_album("1999", None, &[(RG_MBID, "1999")]).await;
    assert!(
        matches!(verdict, MatchVerdict::Confident { .. }),
        "`1999` names `1999`, got {verdict:?}",
    );
}

#[tokio::test]
async fn a_year_parsed_apart_from_the_album_is_none_of_its_numbers() {
    // The scan parses the folder `Netsky (2010)` to the album `Netsky` and the
    // year 2010, so the year reaches the matcher beside the title, never in it.
    let verdict = verdict_for_album("Netsky", Some(LISTED_YEAR), &[(RG_MBID, "Netsky")]).await;
    assert!(
        matches!(verdict, MatchVerdict::Confident { .. }),
        "a year parsed apart from the album leaves `Netsky` naming `Netsky`, got {verdict:?}",
    );
}

#[tokio::test]
async fn the_exact_volume_is_confident_beside_a_sibling_volume() {
    let verdict = verdict_for_album(
        "Jalapeno Funk Vol 7",
        None,
        &[
            (SIBLING_RG_MBID, "Jalapeno Funk, Vol. 8"),
            (RG_MBID, "Jalapeno Funk, Vol. 7"),
        ],
    )
    .await;
    let candidate = match verdict {
        MatchVerdict::Confident { pick, .. } => pick,
        other => panic!("the exact volume is confident beside its sibling, got {other:?}"),
    };
    assert_eq!(
        MusicRef {
            artist: mbid(ARTIST_MBID),
            release_group: mbid(RG_MBID),
        },
        candidate.id,
        "the exact volume's release group is the confident pick",
    );
}

#[tokio::test]
async fn a_zero_padded_number_names_the_same_release() {
    let verdict = verdict_for_album(
        "Harbour Boat Trips Vol. 02 Copenhagen",
        None,
        &[(RG_MBID, "Harbour Boat Trips Vol. 2: Copenhagen")],
    )
    .await;
    assert!(
        matches!(verdict, MatchVerdict::Confident { .. }),
        "`Vol. 02` and `Vol. 2` carry the same number, got {verdict:?}",
    );
}

#[tokio::test]
async fn a_dotted_volume_is_told_from_its_sibling_volume() {
    // The folder `Modeselektion Vol.03` parses to `Modeselektion Vol 03`.
    let verdict = verdict_for_album(
        "Modeselektion Vol 03",
        None,
        &[
            (SIBLING_RG_MBID, "Modeselektion Vol.02"),
            (RG_MBID, "Modeselektion Vol.03"),
        ],
    )
    .await;
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(ARTIST_MBID),
                    release_group: mbid(RG_MBID),
                },
                title: "Modeselektion Vol.03".to_owned(),
                year: Some(LISTED_YEAR),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts("Radiohead", ReleaseType::Album, true, true),
            },
            runners_up: vec![Candidate {
                id: MusicRef {
                    artist: mbid(ARTIST_MBID),
                    release_group: mbid(SIBLING_RG_MBID),
                },
                title: "Modeselektion Vol.02".to_owned(),
                year: Some(LISTED_YEAR),
                poster_url: None,
                title_score: 0.89,
                numbers_agree: false,
                facts: music_facts("Radiohead", ReleaseType::Album, true, false),
            }],
        },
        verdict,
        "the exact dotted volume is confident beside its sibling",
    );
}

#[tokio::test]
async fn keyless_music_candidate_is_dropped_before_verdict() {
    // A release group whose title matches the query exactly but which carries no
    // artist-credit has no add key: the artist MBID adoption upserts on is
    // absent. Such a row must be dropped before the verdict — never occupy the
    // confident slot — so a sole keyless perfect-title candidate is NoMatch, not
    // Confident.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 1,
            "offset": 0,
            "release-groups": [
                {
                    "id": RG_MBID,
                    "title": "OK Computer",
                    "primary-type": "Album",
                    "first-release-date": "1997-05-21",
                    "score": 100
                }
            ]
        })))
        .mount(&server)
        .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Radiohead", "OK Computer", Some(1997), None),
    )
    .await
    .expect("match runs");
    assert_eq!(MatchVerdict::NoMatch, verdict);
}

fn release_group_row(
    id: &str,
    title: &str,
    date: &str,
    credits: &[(&str, &str, &str)],
) -> serde_json::Value {
    let artist_credit: Vec<serde_json::Value> = credits
        .iter()
        .map(|(name, artist, joinphrase)| {
            serde_json::json!({
                "name": name,
                "joinphrase": joinphrase,
                "artist": { "id": artist, "name": name }
            })
        })
        .collect();
    serde_json::json!({
        "id": id,
        "title": title,
        "primary-type": "Single",
        "first-release-date": date,
        "artist-credit": artist_credit,
        "score": 100
    })
}

async fn musicbrainz_answering(query: &str, rows: Vec<serde_json::Value>) -> MockServer {
    let server = MockServer::start().await;
    answer_once(&server, query, rows).await;
    server
}

async fn answer_once(server: &MockServer, query: &str, rows: Vec<serde_json::Value>) {
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("query", query))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": rows.len(),
            "offset": 0,
            "release-groups": rows
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn music_search_scopes_the_query_to_the_folder_artist() {
    let server = musicbrainz_answering(
        r"(releasegroup:(Cross The Line) AND artistname:(Camo \& Krooked))^4 OR releasegroup:(Cross The Line)",
        vec![
            release_group_row(
                POCKETBOOKS_RG_MBID,
                "Cross the Line",
                "2007-05-14",
                &[("Pocketbooks", POCKETBOOKS_MBID, "")],
            ),
            release_group_row(
                CROSS_THE_LINE_RG_MBID,
                "Cross the Line",
                "2011-11-14",
                &[
                    ("Camo & Krooked", CAMO_AND_KROOKED_MBID, " feat. "),
                    ("Ayah Marar", AYAH_MARAR_MBID, ""),
                ],
            ),
        ],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Camo & Krooked", "Cross The Line", None, None),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(CAMO_AND_KROOKED_MBID),
                    release_group: mbid(CROSS_THE_LINE_RG_MBID),
                },
                title: "Cross the Line".to_owned(),
                year: Some(2011),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts(
                    "Camo & Krooked feat. Ayah Marar",
                    ReleaseType::Single,
                    true,
                    true
                ),
            },
            runners_up: vec![],
        },
        verdict,
        "Camo & Krooked's release ranks above Pocketbooks' of the same title",
    );
}

#[tokio::test]
async fn music_search_asks_for_the_files_release_group() {
    let server = musicbrainz_answering(
        "rgid:dbb8eb62-553c-4c5a-9133-5a301816adbb OR (releasegroup:(Turn It Up) AND artistname:(Will Clarke))^4 OR releasegroup:(Turn It Up)",
        vec![release_group_row(
            TURN_IT_UP_RG_MBID,
            "Turn It Up",
            "2015-11-06",
            &[("Will Clarke", WILL_CLARKE_MBID, "")],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Will Clarke", "Turn It Up", None, Some(TURN_IT_UP_RG_MBID)),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(WILL_CLARKE_MBID),
                    release_group: mbid(TURN_IT_UP_RG_MBID),
                },
                title: "Turn It Up".to_owned(),
                year: Some(2015),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts("Will Clarke", ReleaseType::Single, true, true),
            },
            runners_up: vec![],
        },
        verdict,
        "the release group the files name is searched for and adopted on its score",
    );
}

#[tokio::test]
async fn a_tagged_release_group_matches_a_differently_spelled_folder_artist() {
    let server = musicbrainz_answering(
        "rgid:7ec509b2-e5a6-4f26-9a5a-09e08a5881d3 OR (releasegroup:(Morning Light) AND artistname:(NuLogic))^4 OR releasegroup:(Morning Light)",
        vec![release_group_row(
            MORNING_LIGHT_RG_MBID,
            "Morning Light",
            "2013",
            &[("Nu:Logic", NU_LOGIC_MBID, "")],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder(
            "NuLogic",
            "Morning Light",
            None,
            Some(MORNING_LIGHT_RG_MBID),
        ),
    )
    .await
    .expect("match runs");
    let title_score = music_title_score("NuLogic", "Morning Light", "Nu:Logic", "Morning Light");
    assert!(
        (title_score - 0.967).abs() < 0.001,
        "`NuLogic` against `Nu:Logic` scores about 0.967, scored {title_score}",
    );
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(NU_LOGIC_MBID),
                    release_group: mbid(MORNING_LIGHT_RG_MBID),
                },
                title: "Morning Light".to_owned(),
                year: Some(2013),
                poster_url: None,
                title_score,
                numbers_agree: true,
                facts: music_facts("Nu:Logic", ReleaseType::Single, true, true),
            },
            runners_up: vec![],
        },
        verdict,
        "the tagged release group is the confident pick",
    );
}

#[tokio::test]
async fn music_search_finds_an_album_the_title_search_misses() {
    let server = musicbrainz_answering(
        "(releasegroup:(Memoria) AND artistname:(Trentemøller))^4 OR releasegroup:(Memoria)",
        vec![release_group_row(
            MEMORIA_RG_MBID,
            "Memoria",
            "2022-02-11",
            &[("Trentemøller", TRENTEMOLLER_MBID, "")],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Trentemøller", "Memoria", Some(2022), None),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(TRENTEMOLLER_MBID),
                    release_group: mbid(MEMORIA_RG_MBID),
                },
                title: "Memoria".to_owned(),
                year: Some(2022),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts("Trentemøller", ReleaseType::Single, true, true),
            },
            runners_up: vec![],
        },
        verdict,
        "the artist-scoped search offers Trentemøller's Memoria",
    );
}

#[tokio::test]
async fn a_tagged_release_group_scoring_low_only_joins_the_review() {
    let server = musicbrainz_answering(
        r"rgid:3e38fea7-4aa9-4932-b084-e021037d865e OR (releasegroup:(Cross The Line) AND artistname:(Camo \& Krooked))^4 OR releasegroup:(Cross The Line)",
        vec![release_group_row(
            POCKETBOOKS_RG_MBID,
            "Cross the Line",
            "2007-05-14",
            &[("Pocketbooks", POCKETBOOKS_MBID, "")],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder(
            "Camo & Krooked",
            "Cross The Line",
            None,
            Some(POCKETBOOKS_RG_MBID),
        ),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::NeedsReview(vec![Candidate {
            id: MusicRef {
                artist: mbid(POCKETBOOKS_MBID),
                release_group: mbid(POCKETBOOKS_RG_MBID),
            },
            title: "Cross the Line".to_owned(),
            year: Some(2007),
            poster_url: None,
            title_score: music_title_score(
                "Camo & Krooked",
                "Cross The Line",
                "Pocketbooks",
                "Cross the Line",
            ),
            numbers_agree: true,
            facts: music_facts("Pocketbooks", ReleaseType::Single, false, true),
        }]),
        verdict,
        "a tag naming another artist's release only adds a review candidate",
    );
}

async fn verdict_listing(
    artist: &str,
    album: &str,
    tagged: Option<&MbId>,
    rows: Vec<serde_json::Value>,
) -> MatchVerdict<MusicRef> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": rows.len(),
            "offset": 0,
            "release-groups": rows
        })))
        .mount(&server)
        .await;
    match_music(
        &musicbrainz_provider(&server),
        &folder(artist, album, None, tagged.map(MbId::as_str)),
    )
    .await
    .expect("match runs")
}

#[tokio::test]
async fn a_release_carrying_the_folder_numbers_ranks_above_a_slightly_higher_sibling_volume() {
    // The folder `LTJ Bukem/Producer 05 [Good Looking]`: the artist-scoped
    // search lists the whole Producer series, and `Producer 01` scores above
    // `Producer 05: Rarities` on the title alone.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 2,
            "offset": 0,
            "release-groups": [
                release_group_row(
                    PRODUCER_01_RG_MBID,
                    "Producer 01",
                    "2000",
                    &[("LTJ Bukem", LTJ_BUKEM_MBID, "")],
                ),
                release_group_row(
                    PRODUCER_05_RG_MBID,
                    "Producer 05: Rarities",
                    "2002",
                    &[("LTJ Bukem", LTJ_BUKEM_MBID, "")],
                ),
            ]
        })))
        .mount(&server)
        .await;
    let album = "Producer 05 [Good Looking]";
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("LTJ Bukem", album, None, None),
    )
    .await
    .expect("match runs");
    let rarities = music_title_score("LTJ Bukem", album, "LTJ Bukem", "Producer 05: Rarities");
    let first_volume = music_title_score("LTJ Bukem", album, "LTJ Bukem", "Producer 01");
    assert!(
        first_volume - SIBLING_RANK_PENALTY < rarities && rarities < first_volume,
        "`Producer 01` scores {first_volume}, above `Producer 05: Rarities` at {rarities} by \
         less than the penalty",
    );
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            Candidate {
                id: MusicRef {
                    artist: mbid(LTJ_BUKEM_MBID),
                    release_group: mbid(PRODUCER_05_RG_MBID),
                },
                title: "Producer 05: Rarities".to_owned(),
                year: Some(2002),
                poster_url: None,
                title_score: rarities,
                numbers_agree: true,
                facts: music_facts("LTJ Bukem", ReleaseType::Single, true, false),
            },
            Candidate {
                id: MusicRef {
                    artist: mbid(LTJ_BUKEM_MBID),
                    release_group: mbid(PRODUCER_01_RG_MBID),
                },
                title: "Producer 01".to_owned(),
                year: Some(2000),
                poster_url: None,
                title_score: first_volume,
                numbers_agree: false,
                facts: music_facts("LTJ Bukem", ReleaseType::Single, true, false),
            },
        ]),
        verdict,
        "the volume carrying the folder's number ranks above a slightly higher sibling volume",
    );
}

#[tokio::test]
async fn a_far_higher_scoring_release_with_other_numbers_still_ranks_first() {
    // The folder `Gramatik/Water For The Soul`: the right release is titled
    // `Water 4 the Soul`, whose `4` is a number the folder title lacks.
    let album = "Water For The Soul";
    let gramatik =
        |id, title, date| release_group_row(id, title, date, &[("Gramatik", GRAMATIK_MBID, "")]);
    let verdict = verdict_listing(
        "Gramatik",
        album,
        None,
        vec![
            gramatik(THE_AGE_OF_REASON_RG_MBID, "The Age of Reason", "2014"),
            gramatik(WATER_4_THE_SOUL_RG_MBID, "Water 4 the Soul", "2009"),
            gramatik(WATER_4_THE_SOUL_II_RG_MBID, "Water 4 The Soul II", "2022"),
        ],
    )
    .await;
    let candidate = |id, title: &str, year, numbers_agree| Candidate {
        id: MusicRef {
            artist: mbid(GRAMATIK_MBID),
            release_group: mbid(id),
        },
        title: title.to_owned(),
        year: Some(year),
        poster_url: None,
        title_score: music_title_score("Gramatik", album, "Gramatik", title),
        numbers_agree,
        facts: music_facts(
            "Gramatik",
            ReleaseType::Single,
            true,
            CONFIDENT_THRESHOLD <= title_score(album, title),
        ),
    };
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            candidate(WATER_4_THE_SOUL_RG_MBID, "Water 4 the Soul", 2009, false),
            candidate(
                WATER_4_THE_SOUL_II_RG_MBID,
                "Water 4 The Soul II",
                2022,
                false
            ),
            candidate(THE_AGE_OF_REASON_RG_MBID, "The Age of Reason", 2014, true),
        ]),
        verdict,
        "the release matching the folder title outranks an unrelated title scoring far lower",
    );
}

#[tokio::test]
async fn a_sibling_volume_scoring_more_than_the_penalty_higher_still_ranks_first() {
    // The folder `Various Artists/Selected Label Works 5 [Permanent Vacation]`:
    // the sibling `Selected Label Works 4` scores 0.89, ahead of the unrelated
    // `Selected Works 5` at 0.841 by more than the penalty.
    let album = "Selected Label Works 5 [Permanent Vacation]";
    let various = |id, title, date| {
        release_group_row(
            id,
            title,
            date,
            &[("Various Artists", VARIOUS_ARTISTS_MBID, "")],
        )
    };
    let verdict = verdict_listing(
        "Various Artists",
        album,
        None,
        vec![
            various(SELECTED_WORKS_5_RG_MBID, "Selected Works 5", "2024"),
            various(
                SELECTED_LABEL_WORKS_4_RG_MBID,
                "Selected Label Works 4",
                "2013",
            ),
        ],
    )
    .await;
    let score = |title| music_title_score("Various Artists", album, "Various Artists", title);
    let sibling = score("Selected Label Works 4");
    let unrelated = score("Selected Works 5");
    assert!(
        unrelated < sibling - SIBLING_RANK_PENALTY,
        "`Selected Label Works 4` scores {sibling}, above `Selected Works 5` at {unrelated} by \
         more than the penalty",
    );
    let candidate = |id, title: &str, year, title_score, numbers_agree| Candidate {
        id: MusicRef {
            artist: mbid(VARIOUS_ARTISTS_MBID),
            release_group: mbid(id),
        },
        title: title.to_owned(),
        year: Some(year),
        poster_url: None,
        title_score,
        numbers_agree,
        facts: music_facts(
            "Various Artists",
            ReleaseType::Single,
            true,
            CONFIDENT_THRESHOLD <= title_score,
        ),
    };
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            candidate(
                SELECTED_LABEL_WORKS_4_RG_MBID,
                "Selected Label Works 4",
                2013,
                sibling,
                false
            ),
            candidate(
                SELECTED_WORKS_5_RG_MBID,
                "Selected Works 5",
                2024,
                unrelated,
                true
            ),
        ]),
        verdict,
        "a sibling volume scoring more than the penalty higher still ranks first",
    );
}

fn start_a_fire_by_saer() -> serde_json::Value {
    release_group_row(
        START_A_FIRE_RG_MBID,
        "Start A Fire",
        "2020",
        &[("SAER", SAER_MBID, "")],
    )
}

#[tokio::test]
async fn a_release_crediting_no_artist_like_the_folder_artist_is_not_offered() {
    // The folder `Smirk/Start A Fire`: MusicBrainz lists only SAER's release
    // of that title, whose artist scores 0.633 against `Smirk`.
    let verdict =
        verdict_listing("Smirk", "Start A Fire", None, vec![start_a_fire_by_saer()]).await;
    assert_eq!(
        MatchVerdict::NoMatch,
        verdict,
        "another artist's release of the folder's title is not offered",
    );
}

#[tokio::test]
async fn a_release_tagged_on_the_files_is_offered_whatever_its_artist() {
    let verdict = verdict_listing(
        "Smirk",
        "Start A Fire",
        Some(&mbid(START_A_FIRE_RG_MBID)),
        vec![start_a_fire_by_saer()],
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![Candidate {
            id: MusicRef {
                artist: mbid(SAER_MBID),
                release_group: mbid(START_A_FIRE_RG_MBID),
            },
            title: "Start A Fire".to_owned(),
            year: Some(2020),
            poster_url: None,
            title_score: music_title_score("Smirk", "Start A Fire", "SAER", "Start A Fire"),
            numbers_agree: true,
            facts: music_facts("SAER", ReleaseType::Single, false, true),
        }]),
        verdict,
        "the release group the files are tagged with is offered though its artist differs",
    );
}

#[tokio::test]
async fn a_compilation_the_files_are_tagged_with_is_offered_in_an_artist_folder() {
    // The folder `Kraak & Smaak/Jalapeno Funk Vol 11` holds a compilation
    // MusicBrainz credits to Various Artists.
    let compilation = jalapeno_funk_11_candidate();
    assert!(
        compilation.title_score < REVIEW_FLOOR,
        "the compilation scores {}, below the review floor",
        compilation.title_score,
    );
    let verdict = verdict_listing(
        "Kraak & Smaak",
        JALAPENO_FUNK_11_FOLDER,
        Some(&mbid(JALAPENO_FUNK_11_RG_MBID)),
        vec![homestuck_11_row(), jalapeno_funk_11_row()],
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![compilation]),
        verdict,
        "the compilation the files are tagged with is offered though it scores below the floor",
    );
}

#[tokio::test]
async fn a_tagged_release_group_the_search_leaves_out_is_fetched_by_its_id() {
    // For a common title the title clauses fill the 25 results and push out the
    // unboosted `rgid:` match, as for `Kraak & Smaak/Jalapeno Funk Vol 11`.
    let server = musicbrainz_answering(
        r"rgid:9695d7b4-6ecd-470c-ada3-2bb5e3138fe1 OR (releasegroup:(Jalapeno Funk Vol 11) AND artistname:(Kraak \& Smaak))^4 OR releasegroup:(Jalapeno Funk Vol 11)",
        vec![homestuck_11_row()],
    )
    .await;
    answer_once(
        &server,
        "rgid:9695d7b4-6ecd-470c-ada3-2bb5e3138fe1",
        vec![jalapeno_funk_11_row()],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder(
            "Kraak & Smaak",
            JALAPENO_FUNK_11_FOLDER,
            None,
            Some(JALAPENO_FUNK_11_RG_MBID),
        ),
    )
    .await
    .expect("match runs");
    let by_id = jalapeno_funk_11_candidate();
    assert_eq!(
        MatchVerdict::NeedsReview(vec![Candidate {
            facts: CandidateFacts {
                folder_named: false,
                ..by_id.facts.clone()
            },
            ..by_id
        }]),
        verdict,
        "the tagged compilation the search left out is fetched by its id and offered",
    );
}

#[tokio::test]
async fn a_release_the_files_are_tagged_with_is_offered_whatever_its_title() {
    // The folder `Monty Luke And Tasho/Paranoid` holds the EP MusicBrainz titles
    // `Black Catalogue REWINDS 003`.
    let artist = "Monty Luke And Tasho";
    let album = "Paranoid";
    let ep = "Black Catalogue REWINDS 003";
    let title_score = music_title_score(artist, album, "Monty Luke", ep);
    assert!(
        title_score < REVIEW_FLOOR,
        "the EP scores {title_score}, below the review floor",
    );
    let verdict = verdict_listing(
        artist,
        album,
        Some(&mbid(REWINDS_003_RG_MBID)),
        vec![
            release_group_row(
                PARANOID_RG_MBID,
                album,
                "2025-07-02",
                &[(
                    "Dexter and The Moonrocks",
                    DEXTER_AND_THE_MOONROCKS_MBID,
                    "",
                )],
            ),
            release_group_row(
                REWINDS_003_RG_MBID,
                ep,
                "2019-11-15",
                &[
                    ("Monty Luke", MONTY_LUKE_MBID, " & "),
                    ("Tasho", TASHO_MBID, ""),
                ],
            ),
        ],
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![Candidate {
            id: MusicRef {
                artist: mbid(MONTY_LUKE_MBID),
                release_group: mbid(REWINDS_003_RG_MBID),
            },
            title: ep.to_owned(),
            year: Some(2019),
            poster_url: None,
            title_score,
            numbers_agree: false,
            facts: music_facts("Monty Luke & Tasho", ReleaseType::Single, false, false),
        }]),
        verdict,
        "the EP the files are tagged with is offered though its title differs from the folder's",
    );
}

#[tokio::test]
async fn a_tagged_release_group_leads_the_review_above_higher_scoring_releases() {
    let verdict = verdict_listing(
        "Gramatik",
        "Water For The Soul",
        Some(&mbid(THE_AGE_OF_REASON_RG_MBID)),
        water_for_the_soul_rows(),
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            water_for_the_soul_candidate(
                THE_AGE_OF_REASON_RG_MBID,
                "The Age of Reason",
                2014,
                true
            ),
            water_for_the_soul_candidate(WATER_4_THE_SOUL_RG_MBID, "Water 4 the Soul", 2009, false),
            water_for_the_soul_candidate(
                WATER_4_THE_SOUL_II_RG_MBID,
                "Water 4 The Soul II",
                2022,
                false
            ),
        ]),
        verdict,
        "the release group the files are tagged with is listed first, the rest in rank order",
    );
}

#[tokio::test]
async fn a_tagged_release_group_scoring_below_the_floor_leads_the_review() {
    let album = "Water For The Soul";
    let title_score = music_title_score("Gramatik", album, "SAER", "Start A Fire");
    assert!(
        title_score < REVIEW_FLOOR,
        "SAER's release scores {title_score}, below the review floor",
    );
    let mut rows = water_for_the_soul_rows();
    rows.push(start_a_fire_by_saer());
    let verdict = verdict_listing("Gramatik", album, Some(&mbid(START_A_FIRE_RG_MBID)), rows).await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            Candidate {
                id: MusicRef {
                    artist: mbid(SAER_MBID),
                    release_group: mbid(START_A_FIRE_RG_MBID),
                },
                title: "Start A Fire".to_owned(),
                year: Some(2020),
                poster_url: None,
                title_score,
                numbers_agree: true,
                facts: music_facts("SAER", ReleaseType::Single, false, false),
            },
            water_for_the_soul_candidate(WATER_4_THE_SOUL_RG_MBID, "Water 4 the Soul", 2009, false),
            water_for_the_soul_candidate(
                WATER_4_THE_SOUL_II_RG_MBID,
                "Water 4 The Soul II",
                2022,
                false
            ),
            water_for_the_soul_candidate(
                THE_AGE_OF_REASON_RG_MBID,
                "The Age of Reason",
                2014,
                true
            ),
        ]),
        verdict,
        "the tagged release group below the floor is listed first, above every ranked release",
    );
}

#[tokio::test]
async fn a_tagged_release_group_below_the_floor_holds_a_confident_one_for_proof() {
    let verdict = verdict_listing(
        "Camo & Krooked",
        "Cross The Line",
        Some(&mbid(START_A_FIRE_RG_MBID)),
        cross_the_line_rows(vec![start_a_fire_by_saer()]),
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            Candidate {
                id: MusicRef {
                    artist: mbid(SAER_MBID),
                    release_group: mbid(START_A_FIRE_RG_MBID),
                },
                title: "Start A Fire".to_owned(),
                year: Some(2020),
                poster_url: None,
                title_score: music_title_score(
                    "Camo & Krooked",
                    "Cross The Line",
                    "SAER",
                    "Start A Fire"
                ),
                numbers_agree: true,
                facts: music_facts("SAER", ReleaseType::Single, false, false),
            },
            cross_the_line_by_camo_and_krooked(),
        ]),
        verdict,
        "files naming another release group than the confident score's go to the proof, the \
         tagged group first",
    );
}

#[tokio::test]
async fn a_tagged_release_group_above_the_floor_holds_a_higher_confident_one_for_proof() {
    let verdict = verdict_listing(
        "Camo & Krooked",
        "Cross The Line",
        Some(&mbid(POCKETBOOKS_RG_MBID)),
        cross_the_line_rows(Vec::new()),
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![
            Candidate {
                id: MusicRef {
                    artist: mbid(POCKETBOOKS_MBID),
                    release_group: mbid(POCKETBOOKS_RG_MBID),
                },
                title: "Cross the Line".to_owned(),
                year: Some(2007),
                poster_url: None,
                title_score: music_title_score(
                    "Camo & Krooked",
                    "Cross The Line",
                    "Pocketbooks",
                    "Cross the Line",
                ),
                numbers_agree: true,
                facts: music_facts("Pocketbooks", ReleaseType::Single, false, true),
            },
            cross_the_line_by_camo_and_krooked(),
        ]),
        verdict,
        "a tagged release group leads the proof ahead of a higher confident score",
    );
}

#[tokio::test]
async fn a_remixer_spelled_unlike_the_folder_artist_is_still_offered() {
    // The folder `AllttA/Alltta - Choo Choo (Alligatorz Remix)` holds the remix
    // single MusicBrainz credits to Alligatorz alone: its artist scores 0.798,
    // the lowest of every right release the review-screen sweeps adopted.
    let album = "Choo Choo (Alligatorz Remix)";
    let verdict = verdict_listing(
        "AllttA",
        album,
        None,
        vec![release_group_row(
            CHOO_CHOO_RG_MBID,
            album,
            "2023",
            &[("Alligatorz", ALLIGATORZ_MBID, "")],
        )],
    )
    .await;
    assert_eq!(
        MatchVerdict::NeedsReview(vec![Candidate {
            id: MusicRef {
                artist: mbid(ALLIGATORZ_MBID),
                release_group: mbid(CHOO_CHOO_RG_MBID),
            },
            title: "Choo Choo (Alligatorz Remix)".to_owned(),
            year: Some(2023),
            poster_url: None,
            title_score: music_title_score("AllttA", album, "Alligatorz", album),
            numbers_agree: true,
            facts: music_facts("Alligatorz", ReleaseType::Single, false, true),
        }]),
        verdict,
        "the remixer's release is offered for the original artist's folder",
    );
}

#[tokio::test]
async fn a_folder_artist_credited_after_another_artist_names_the_album() {
    let server = musicbrainz_answering(
        "(releasegroup:(Anassa) AND artistname:(Moderator))^4 OR releasegroup:(Anassa)",
        vec![release_group_row(
            ANASSA_RG_MBID,
            "Anassa",
            "2023-08-18",
            &[
                ("Billa Qause", BILLA_QAUSE_MBID, " • "),
                ("Drips Zacheer", DRIPS_ZACHEER_MBID, " • "),
                ("Moderator", MODERATOR_MBID, " • "),
                ("Mononome", MONONOME_MBID, ""),
            ],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Moderator", "Anassa", Some(2023), None),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(MODERATOR_MBID),
                    release_group: mbid(ANASSA_RG_MBID),
                },
                title: "Anassa".to_owned(),
                year: Some(2023),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts(
                    "Billa Qause • Drips Zacheer • Moderator • Mononome",
                    ReleaseType::Single,
                    true,
                    true
                ),
            },
            runners_up: vec![],
        },
        verdict,
        "the folder artist, credited third, names the album and is its add key",
    );
}

#[tokio::test]
async fn a_featured_folder_artist_names_the_album() {
    let server = musicbrainz_answering(
        "(releasegroup:(Amazing) AND artistname:(Shy FX))^4 OR releasegroup:(Amazing)",
        vec![release_group_row(
            AMAZING_RG_MBID,
            "Amazing",
            "2022-05-11",
            &[
                ("Voltage", VOLTAGE_MBID, " & "),
                ("Shy FX", SHY_FX_MBID, " feat. "),
                ("Agent Sasco", AGENT_SASCO_MBID, ""),
            ],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Shy FX", "Amazing", Some(2022), None),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(SHY_FX_MBID),
                    release_group: mbid(AMAZING_RG_MBID),
                },
                title: "Amazing".to_owned(),
                year: Some(2022),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts(
                    "Voltage & Shy FX feat. Agent Sasco",
                    ReleaseType::Single,
                    true,
                    true
                ),
            },
            runners_up: vec![],
        },
        verdict,
        "the credited folder artist names the album, titled with the whole credit",
    );
}

#[tokio::test]
async fn credited_artists_scoring_alike_key_the_album_on_the_first() {
    let server = musicbrainz_answering(
        "(releasegroup:(Amazing) AND artistname:(Shy FX))^4 OR releasegroup:(Amazing)",
        vec![release_group_row(
            AMAZING_RG_MBID,
            "Amazing",
            "2022-05-11",
            &[("Shy FX", SHY_FX_MBID, " & "), ("Shy FX", VOLTAGE_MBID, "")],
        )],
    )
    .await;
    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Shy FX", "Amazing", Some(2022), None),
    )
    .await
    .expect("match runs");
    assert_eq!(
        MatchVerdict::Confident {
            pick: Candidate {
                id: MusicRef {
                    artist: mbid(SHY_FX_MBID),
                    release_group: mbid(AMAZING_RG_MBID),
                },
                title: "Amazing".to_owned(),
                year: Some(2022),
                poster_url: None,
                title_score: 1.0,
                numbers_agree: true,
                facts: music_facts("Shy FX & Shy FX", ReleaseType::Single, true, true),
            },
            runners_up: vec![],
        },
        verdict,
        "of two credits scoring alike, the first in credit order is the add key",
    );
}

fn water_for_the_soul_rows() -> Vec<serde_json::Value> {
    let gramatik =
        |id, title, date| release_group_row(id, title, date, &[("Gramatik", GRAMATIK_MBID, "")]);
    vec![
        gramatik(THE_AGE_OF_REASON_RG_MBID, "The Age of Reason", "2014"),
        gramatik(WATER_4_THE_SOUL_RG_MBID, "Water 4 the Soul", "2009"),
        gramatik(WATER_4_THE_SOUL_II_RG_MBID, "Water 4 The Soul II", "2022"),
    ]
}

fn water_for_the_soul_candidate(
    id: &str,
    title: &str,
    year: u16,
    numbers_agree: bool,
) -> Candidate<MusicRef> {
    Candidate {
        id: MusicRef {
            artist: mbid(GRAMATIK_MBID),
            release_group: mbid(id),
        },
        title: title.to_owned(),
        year: Some(year),
        poster_url: None,
        title_score: music_title_score("Gramatik", "Water For The Soul", "Gramatik", title),
        numbers_agree,
        facts: music_facts(
            "Gramatik",
            ReleaseType::Single,
            true,
            CONFIDENT_THRESHOLD <= title_score("Water For The Soul", title),
        ),
    }
}

fn cross_the_line_rows(extra: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    let mut rows = vec![
        release_group_row(
            POCKETBOOKS_RG_MBID,
            "Cross the Line",
            "2007-05-14",
            &[("Pocketbooks", POCKETBOOKS_MBID, "")],
        ),
        release_group_row(
            CROSS_THE_LINE_RG_MBID,
            "Cross the Line",
            "2011-11-14",
            &[
                ("Camo & Krooked", CAMO_AND_KROOKED_MBID, " feat. "),
                ("Ayah Marar", AYAH_MARAR_MBID, ""),
            ],
        ),
    ];
    rows.extend(extra);
    rows
}

fn cross_the_line_by_camo_and_krooked() -> Candidate<MusicRef> {
    Candidate {
        id: MusicRef {
            artist: mbid(CAMO_AND_KROOKED_MBID),
            release_group: mbid(CROSS_THE_LINE_RG_MBID),
        },
        title: "Cross the Line".to_owned(),
        year: Some(2011),
        poster_url: None,
        title_score: 1.0,
        numbers_agree: true,
        facts: music_facts(
            "Camo & Krooked feat. Ayah Marar",
            ReleaseType::Single,
            true,
            true,
        ),
    }
}

fn homestuck_11_row() -> serde_json::Value {
    release_group_row(
        HOMESTUCK_11_RG_MBID,
        "Homestuck Vol. 11",
        "2018-07-20",
        &[("Homestuck", HOMESTUCK_MBID, "")],
    )
}

fn jalapeno_funk_11_row() -> serde_json::Value {
    release_group_row(
        JALAPENO_FUNK_11_RG_MBID,
        JALAPENO_FUNK_11,
        "2019",
        &[("Various Artists", VARIOUS_ARTISTS_MBID, "")],
    )
}

fn jalapeno_funk_11_candidate() -> Candidate<MusicRef> {
    Candidate {
        id: MusicRef {
            artist: mbid(VARIOUS_ARTISTS_MBID),
            release_group: mbid(JALAPENO_FUNK_11_RG_MBID),
        },
        title: JALAPENO_FUNK_11.to_owned(),
        year: Some(2019),
        poster_url: None,
        title_score: music_title_score(
            "Kraak & Smaak",
            JALAPENO_FUNK_11_FOLDER,
            "Various Artists",
            JALAPENO_FUNK_11,
        ),
        numbers_agree: true,
        facts: music_facts("Various Artists", ReleaseType::Single, false, true),
    }
}

const J_PHLIP_MBID: &str = "bc8ff6cf-feff-405b-b36c-45b929dddf1a";
const BARBARY_COAST_RG_MBID: &str = "2c846901-8fff-4e5d-bf85-cf03676c62ef";
const CLOZEE_MBID: &str = "060fa1be-1db9-46ba-b06c-fb55e4eb895e";
const GANJA_WHITE_NIGHT_MBID: &str = "0bfba3d3-6a04-4779-bb0a-df07df5b0558";
const CHAK_CHEL_RG_MBID: &str = "4d3e1c7b-8c4d-4a55-9b0e-2f0b7f1a6c11";
const COURAGE_RG_MBID: &str = "26c5248c-9a4a-4126-b002-f08656987db1";
const CHAK_CHEL_REMIX: &str = "Chak Chel (CloZee Remix)";

async fn musicbrainz_listing(rows: Vec<serde_json::Value>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": rows.len(),
            "offset": 0,
            "release-groups": rows
        })))
        .mount(&server)
        .await;
    server
}

fn first_listed(verdict: &MatchVerdict<MusicRef>) -> Option<&MusicRef> {
    match verdict {
        MatchVerdict::NeedsReview(candidates) => candidates.first().map(|candidate| &candidate.id),
        MatchVerdict::Confident { .. } | MatchVerdict::NoMatch => None,
    }
}

#[tokio::test]
async fn a_name_with_spaced_initials_finds_the_release_credited_without_the_spaces() {
    // MusicBrainz credits `J.Phlip`, which this query finds and the spaced words alone do not.
    let server = musicbrainz_answering(
        "(releasegroup:(The Barbary Coast EP) AND artistname:(J. Phlip J.Phlip JPhlip))^4 OR releasegroup:(The Barbary Coast EP)",
        vec![release_group_row(
            BARBARY_COAST_RG_MBID,
            "The Barbary Coast EP",
            "2011-08-10",
            &[("J.Phlip", J_PHLIP_MBID, "")],
        )],
    )
    .await;

    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("J. Phlip", "The Barbary Coast EP", None, None),
    )
    .await
    .expect("match runs");

    assert_eq!(
        Some(&MusicRef {
            artist: mbid(J_PHLIP_MBID),
            release_group: mbid(BARBARY_COAST_RG_MBID),
        }),
        first_listed(&verdict),
        "the release another spelling found leads the review, for the files to prove: {verdict:?}",
    );
}

fn clozee_remix_names() -> MusicNames {
    MusicNames {
        credits: vec!["Ganja White Night".to_owned(), "Various Artists".to_owned()],
        albums: vec![CHAK_CHEL_REMIX.to_owned()],
        ..folder(
            "CloZee",
            "Ganja White Night - Chak Chel (CloZee Remix)",
            Some(2019),
            None,
        )
    }
}

#[tokio::test]
async fn a_release_credited_to_a_name_the_files_tag_is_offered_but_never_confident() {
    let server = musicbrainz_listing(vec![
        release_group_row(
            COURAGE_RG_MBID,
            "Courage (Eyezic remix)",
            "2024",
            &[("CloZee", CLOZEE_MBID, "")],
        ),
        release_group_row(
            CHAK_CHEL_RG_MBID,
            CHAK_CHEL_REMIX,
            "2019",
            &[("Ganja White Night", GANJA_WHITE_NIGHT_MBID, "")],
        ),
    ])
    .await;

    let verdict = match_music(&musicbrainz_provider(&server), &clozee_remix_names())
        .await
        .expect("match runs");

    assert_eq!(
        Some(&MusicRef {
            artist: mbid(GANJA_WHITE_NIGHT_MBID),
            release_group: mbid(CHAK_CHEL_RG_MBID),
        }),
        first_listed(&verdict),
        "the single the files credit leads the review, never adopted on a score its tags earn: {verdict:?}",
    );
}

#[tokio::test]
async fn the_files_album_name_without_its_credit_prefix_scores_the_remix() {
    let names = MusicNames {
        credits: Vec::new(),
        albums: Vec::new(),
        ..clozee_remix_names()
    };
    let server = musicbrainz_listing(vec![release_group_row(
        CHAK_CHEL_RG_MBID,
        CHAK_CHEL_REMIX,
        "2019",
        &[
            ("Ganja White Night", GANJA_WHITE_NIGHT_MBID, " & "),
            ("CloZee", CLOZEE_MBID, ""),
        ],
    )])
    .await;

    let verdict = match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");

    assert!(
        matches!(
            &verdict,
            MatchVerdict::Confident { pick, .. } if CONFIDENT_THRESHOLD <= pick.title_score
        ),
        "the album folder read past its credited artist's name is the release's title: {verdict:?}",
    );
}

#[tokio::test]
async fn various_artists_never_joins_the_names_a_release_may_credit() {
    let server = musicbrainz_listing(vec![release_group_row(
        CHAK_CHEL_RG_MBID,
        "Muzique, Vol. 02",
        "2022",
        &[("Various Artists", VARIOUS_ARTISTS_MBID, "")],
    )])
    .await;
    let names = MusicNames {
        credits: vec!["Various Artists".to_owned()],
        albums: vec!["Muzique, Vol. 02".to_owned()],
        ..folder("CloZee", "Muzique Vol 2 - Curated by CloZee", None, None)
    };

    let verdict = match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");

    assert_eq!(
        MatchVerdict::NoMatch,
        verdict,
        "a Various Artists tag lets no compilation in"
    );
}

#[tokio::test]
async fn a_folder_that_does_not_read_is_searched_by_its_files_tags() {
    let server = musicbrainz_answering(
        "rgid:b1392450-e666-3926-a536-22c65f834433 OR (releasegroup:(OK Computer) AND artistname:(Radiohead))^4 OR releasegroup:(OK Computer)",
        vec![release_group_row(
            RG_MBID,
            "OK Computer",
            "1997",
            &[("Radiohead", ARTIST_MBID, "")],
        )],
    )
    .await;
    let names = MusicNames {
        credits: vec!["Radiohead".to_owned()],
        albums: vec!["OK Computer".to_owned()],
        release_groups: vec![mbid(RG_MBID)],
        ..MusicNames::default()
    };

    let verdict = match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");

    assert_eq!(
        Some(&MusicRef {
            artist: mbid(ARTIST_MBID),
            release_group: mbid(RG_MBID),
        }),
        first_listed(&verdict),
        "the tagged release group leads the review for its files to prove: {verdict:?}",
    );
}

#[tokio::test]
async fn files_tagged_with_another_group_than_the_confident_pick_hold_it_for_proof() {
    let server = musicbrainz_listing(vec![
        release_group_row(
            RG_MBID,
            "OK Computer",
            "1997",
            &[("Radiohead", ARTIST_MBID, "")],
        ),
        release_group_row(
            SIBLING_RG_MBID,
            "OK Computer OKNOTOK 1997 2017",
            "2017",
            &[("Radiohead", ARTIST_MBID, "")],
        ),
    ])
    .await;

    let verdict = match_music(
        &musicbrainz_provider(&server),
        &folder("Radiohead", "OK Computer", None, Some(SIBLING_RG_MBID)),
    )
    .await
    .expect("match runs");
    let listed: Vec<MbId> = match &verdict {
        MatchVerdict::NeedsReview(candidates) => candidates
            .iter()
            .map(|candidate| candidate.id.release_group.clone())
            .collect(),
        MatchVerdict::Confident { .. } | MatchVerdict::NoMatch => Vec::new(),
    };

    assert_eq!(
        vec![mbid(SIBLING_RG_MBID), mbid(RG_MBID)],
        listed,
        "the tagged group and then the name's pick go to the proof, the tag first",
    );
}

#[test]
fn an_id_candidate_leads_the_review_over_a_confident_name_match() {
    let lead = tmdb(2);
    assert_eq!(
        MatchVerdict::NeedsReview(vec![scored(2, 0.3, None), scored(1, 0.99, None)]),
        decide(
            vec![scored(1, 0.99, None), scored(2, 0.3, None)],
            None,
            Some(&lead),
        ),
        "the candidate the files name leads whatever it scores and holds the name match back",
    );
}

#[test]
fn an_entity_listed_twice_counts_once_at_its_best_score() {
    assert_eq!(
        MatchVerdict::Confident {
            pick: scored(1, 0.99, None),
            runners_up: vec![],
        },
        decide(
            vec![scored(1, 0.95, None), scored(1, 0.99, None)],
            None,
            None
        ),
        "a duplicate never holds its own entity within the margin",
    );
}

#[test]
fn a_candidate_the_folder_does_not_name_is_never_confident() {
    let unnamed = Candidate {
        facts: CandidateFacts {
            folder_named: false,
            ..CandidateFacts::titled(1.0)
        },
        ..scored(1, 1.0, None)
    };
    assert_eq!(
        MatchVerdict::NeedsReview(vec![unnamed.clone()]),
        decide(vec![unnamed], None, None),
        "a candidate only the files name waits for their proof",
    );
}

#[tokio::test]
async fn a_unit_tagged_with_many_names_asks_for_a_bounded_few() {
    let server = musicbrainz_listing(Vec::new()).await;
    let names = MusicNames {
        credits: (0..50).map(|at| format!("Credit{at:02}")).collect(),
        albums: (0..50).map(|at| format!("Title{at:02}")).collect(),
        ..folder("Artist", "Album", None, None)
    };

    match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");
    let queries: Vec<String> = server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(key, _value)| key == "query")
                .map(|(_key, value)| value.into_owned())
        })
        .collect();

    assert_eq!(
        vec![(true, false, true, false)],
        queries
            .iter()
            .map(|query| (
                query.contains("Credit02"),
                query.contains("Credit03"),
                query.contains("Title02"),
                query.contains("Title03"),
            ))
            .collect::<Vec<_>>(),
        "one query names the folder's artist and album and the first three tag names of each, \
         no more: {queries:?}",
    );
}

#[tokio::test]
async fn a_release_id_whose_group_the_name_search_lists_holds_a_confident_name_pick() {
    let rows = vec![
        release_group_row(
            RG_MBID,
            "OK Computer",
            "1997",
            &[("Radiohead", ARTIST_MBID, "")],
        ),
        release_group_row(
            SIBLING_RG_MBID,
            "OK Computer OKNOTOK 1997 2017",
            "2017",
            &[("Radiohead", ARTIST_MBID, "")],
        ),
    ];
    let server = musicbrainz_answering(
        &format!(
            "reid:{SIBLING_RELEASE_MBID} OR (releasegroup:(OK Computer) AND artistname:(Radiohead))^4 OR releasegroup:(OK Computer)"
        ),
        rows.clone(),
    )
    .await;
    answer_once(
        &server,
        &format!("reid:{SIBLING_RELEASE_MBID}"),
        vec![rows[1].clone()],
    )
    .await;
    let names = MusicNames {
        releases: vec![mbid(SIBLING_RELEASE_MBID)],
        ..folder("Radiohead", "OK Computer", None, None)
    };

    let verdict = match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");

    assert_eq!(
        Some(&MusicRef {
            artist: mbid(ARTIST_MBID),
            release_group: mbid(SIBLING_RG_MBID),
        }),
        first_listed(&verdict),
        "the group the files' release id names leads and holds the name pick for proof: {verdict:?}",
    );
}

#[tokio::test]
async fn a_compilation_named_by_a_release_id_the_name_search_lists_is_offered() {
    let compilation = release_group_row(
        JALAPENO_FUNK_11_RG_MBID,
        JALAPENO_FUNK_11,
        "2019",
        &[("Various Artists", VARIOUS_ARTISTS_MBID, "")],
    );
    let server = musicbrainz_answering(
        &format!(
            r"reid:{JALAPENO_RELEASE_MBID} OR (releasegroup:(Jalapeno Funk Vol 11) AND artistname:(Kraak \& Smaak))^4 OR releasegroup:(Jalapeno Funk Vol 11)"
        ),
        vec![compilation.clone()],
    )
    .await;
    answer_once(
        &server,
        &format!("reid:{JALAPENO_RELEASE_MBID}"),
        vec![compilation],
    )
    .await;
    let names = MusicNames {
        releases: vec![mbid(JALAPENO_RELEASE_MBID)],
        ..folder("Kraak & Smaak", JALAPENO_FUNK_11_FOLDER, None, None)
    };

    let verdict = match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");

    assert_eq!(
        Some(&MusicRef {
            artist: mbid(VARIOUS_ARTISTS_MBID),
            release_group: mbid(JALAPENO_FUNK_11_RG_MBID),
        }),
        first_listed(&verdict),
        "the compilation the files' release id names is offered whatever its artist: {verdict:?}",
    );
}

#[tokio::test]
async fn the_first_group_the_id_search_returns_leads() {
    let kid_a = release_group_row(RG_MBID, "Kid A", "2000", &[("Radiohead", ARTIST_MBID, "")]);
    let kid_a_live = release_group_row(
        SIBLING_RG_MBID,
        "Kid A Live",
        "2001",
        &[("Radiohead", ARTIST_MBID, "")],
    );
    let server = musicbrainz_answering(
        &format!(
            "reid:({KID_A_RELEASE_MBID} OR {SIBLING_RELEASE_MBID}) OR (releasegroup:(Kid A) AND artistname:(Radiohead))^4 OR releasegroup:(Kid A)"
        ),
        vec![kid_a_live.clone()],
    )
    .await;
    answer_once(
        &server,
        &format!("reid:({KID_A_RELEASE_MBID} OR {SIBLING_RELEASE_MBID})"),
        vec![kid_a, kid_a_live],
    )
    .await;
    let names = MusicNames {
        releases: vec![mbid(KID_A_RELEASE_MBID), mbid(SIBLING_RELEASE_MBID)],
        ..folder("Radiohead", "Kid A", None, None)
    };

    let verdict = match_music(&musicbrainz_provider(&server), &names)
        .await
        .expect("match runs");

    assert_eq!(
        Some(&MusicRef {
            artist: mbid(ARTIST_MBID),
            release_group: mbid(RG_MBID),
        }),
        first_listed(&verdict),
        "the group the id search ranks first leads, though only another was listed by name: \
         {verdict:?}",
    );
}
