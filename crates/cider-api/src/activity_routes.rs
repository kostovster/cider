//! `GET /api/activity` — the activity timeline, one newest-first page at a time
//! — and `GET /api/activity/days`, its arrivals and failures by title and day.
//!
//! What cider grabbed, imported, upgraded, failed to download, deleted, and
//! stopped watching once the best quality was reached. Each page carries the
//! `nextCursor` that reads the page after it.
//!
//! Mounted inside the `require_admin_either` data surface. The cursor and the
//! filters are validated here and a value outside the served set is a `400`;
//! every value reaches SQL as a bound parameter. No field carries secret
//! material: titles, release names, failure reasons and ids only.

use axum::Json;
use axum::extract::State;
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_core::GrabTargetKind;
use cider_storage::Storage;
use cider_storage::repo::{
    ActivityCursor, ActivityFilter, ActivityKind, ActivityKinds, ActivityMedia,
    ActivityPage as ActivityRows, ActivityRecord, DayAbout, DayOutcome, DayShow, TitleDay,
    TriedReason,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::time;
use crate::library_state;

const DEFAULT_LIMIT: i64 = 25;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKindView {
    /// A release was sent to a download client.
    Grabbed,
    /// A download was imported into the library.
    Imported,
    /// A better file replaced one in the library.
    Upgraded,
    /// A grab failed: its download ended without an import.
    Failed,
    /// A file left the library, by the operator or by cleanup.
    Deleted,
    /// cider stopped watching the item once its import reached the quality
    /// cutoff.
    AutoUnmonitored,
}

impl From<ActivityKind> for ActivityKindView {
    fn from(kind: ActivityKind) -> Self {
        match kind {
            ActivityKind::Grabbed => Self::Grabbed,
            ActivityKind::Imported => Self::Imported,
            ActivityKind::Upgraded => Self::Upgraded,
            ActivityKind::Failed => Self::Failed,
            ActivityKind::Deleted => Self::Deleted,
            ActivityKind::AutoUnmonitored => Self::AutoUnmonitored,
        }
    }
}

/// The library of the title an entry links to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityMediaView {
    /// A movie (`/admin/movies/{titleId}`).
    Movie,
    /// A series (`/admin/series/{titleId}`); episode and season entries link to
    /// their series.
    Series,
    /// An album (`/admin/albums/{titleId}`).
    Album,
}

impl From<GrabTargetKind> for ActivityMediaView {
    fn from(kind: GrabTargetKind) -> Self {
        match kind {
            GrabTargetKind::Movie => Self::Movie,
            GrabTargetKind::Series => Self::Series,
            GrabTargetKind::Album => Self::Album,
        }
    }
}

impl From<ActivityMedia> for ActivityMediaView {
    fn from(media: ActivityMedia) -> Self {
        match media {
            ActivityMedia::Movie => Self::Movie,
            ActivityMedia::Series => Self::Series,
            ActivityMedia::Album => Self::Album,
        }
    }
}

/// One activity timeline entry. Track rows of one album, and episode rows of
/// one series, written in the same second for the same kind are one entry with
/// a `count`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEntryView {
    /// The entry's unique, stable position; also the cursor that pages past it.
    pub key: String,
    /// When it happened, RFC 3339.
    pub at: String,
    /// What happened.
    pub kind: ActivityKindView,
    /// The library of the title the entry links to; `null` for a grab made
    /// from release search with no library title.
    #[schema(required = true)]
    pub media_type: Option<ActivityMediaView>,
    /// The movie, series or album id the entry links to; `null` for a grab
    /// with no library title and for a movie cleanup removed.
    #[schema(required = true)]
    pub title_id: Option<i64>,
    /// The episode, when the entry is about exactly one.
    #[schema(required = true)]
    pub episode_id: Option<i64>,
    /// The movie, series or album title; the release name for a grab with no
    /// library title.
    pub title: String,
    /// The album's artist.
    #[schema(required = true)]
    pub artist: Option<String>,
    /// The season, for one episode or a season.
    #[schema(required = true)]
    pub season_number: Option<i64>,
    /// The episode number, for one episode.
    #[schema(required = true)]
    pub episode_number: Option<i64>,
    /// The episode's title, for one episode that has a non-empty one.
    #[schema(required = true)]
    pub episode_title: Option<String>,
    /// How many episodes or tracks the entry covers; 1 for everything else.
    pub count: i64,
    /// The release, for a grab or a failure.
    #[schema(required = true)]
    pub release: Option<String>,
    /// Why: a failure's reason (download-client text, sanitised on write), or
    /// an auto-unmonitor's reason code (`cutoff_reached` after an import,
    /// `cutoff_sweep` from applying the cutoff to the existing library).
    #[schema(required = true)]
    pub reason: Option<String>,
}

impl TryFrom<ActivityRecord> for ActivityEntryView {
    type Error = CiderError;

    fn try_from(record: ActivityRecord) -> Result<Self, Self::Error> {
        let at = Timestamp::from_second(record.at).ok().ok_or_else(|| {
            CiderError::Internal(format!("activity time {} is out of range", record.at))
        })?;
        Ok(Self {
            key: record.cursor.to_string(),
            at: rfc3339::print(at),
            kind: record.kind.into(),
            media_type: record.media.map(Into::into),
            title_id: record.title_id,
            episode_id: record.episode_id,
            title: record.title,
            artist: record.artist,
            season_number: record.season_number,
            episode_number: record.episode_number,
            episode_title: record.episode_title,
            count: record.count,
            release: record.release,
            reason: record.reason,
        })
    }
}

/// One newest-first page of the activity timeline.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPage {
    /// Up to `limit` entries, newest first.
    pub items: Vec<ActivityEntryView>,
    /// Pass back as `cursor` for the next, older page; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Query string for the timeline read.
#[derive(Debug, Deserialize)]
pub struct ActivityQuery {
    /// A previous page's `nextCursor`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size, clamped to `1..=50`.
    #[serde(default)]
    pub limit: Option<i64>,
    /// `movie`, `series` or `album`.
    #[serde(default)]
    pub media: Option<String>,
    /// Comma-separated: `grabbed`, `imported`, `upgraded`, `failed`, `deleted`
    /// or `auto_unmonitored`.
    #[serde(default)]
    pub kind: Option<String>,
}

/// `GET /api/activity` — one newest-first page of the activity timeline.
#[utoipa::path(
    get,
    path = "/api/activity",
    tag = "activity",
    operation_id = "listActivity",
    params(
        ("cursor" = Option<String>, Query, description = "A previous page's nextCursor; returns older entries"),
        ("limit" = Option<i64>, Query, description = "Page size, clamped to 1..=50 (default 25)"),
        ("media" = Option<String>, Query, description = "Only entries for this library: movie, series or album"),
        ("kind" = Option<String>, Query, description = "Only entries of these comma-separated kinds: grabbed, imported, upgraded, failed, deleted or auto_unmonitored")
    ),
    responses(
        (status = 200, description = "One newest-first page of the activity timeline", body = ActivityPage),
        (status = 400, description = "A malformed cursor, or a media or kind the timeline does not serve"),
        (status = 401, description = "The request is unauthenticated")
    ),
    security(("api_key" = []))
)]
pub async fn list_activity(
    State(storage): State<Storage>,
    query: AppQuery<ActivityQuery>,
) -> Result<Json<ActivityPage>, CiderError> {
    let query = query.into_inner();
    let before = cursor(query.cursor.as_deref())?;
    let kinds = query
        .kind
        .as_deref()
        .map(|codes| {
            codes
                .split(',')
                .map(|code| {
                    ActivityKind::parse(code.trim()).ok_or_else(|| {
                        CiderError::BadRequest(
                            "unknown activity kind; expected grabbed, imported, upgraded, \
                             failed, deleted or auto_unmonitored"
                                .to_owned(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .and_then(ActivityKinds::new);
    let filter = ActivityFilter {
        media: query
            .media
            .as_deref()
            .map(|code| {
                ActivityMedia::parse(code).ok_or_else(|| {
                    CiderError::BadRequest(
                        "unknown activity media; expected movie, series or album".to_owned(),
                    )
                })
            })
            .transpose()?,
        kinds,
    };
    let rows = storage
        .activity()
        .page(filter, before, query.limit.unwrap_or(DEFAULT_LIMIT))
        .await?;
    Ok(Json(page_view(rows)?))
}

fn cursor(text: Option<&str>) -> Result<Option<ActivityCursor>, CiderError> {
    text.map(|text| {
        ActivityCursor::parse(text).ok_or_else(|| {
            CiderError::BadRequest(
                "malformed activity cursor; pass back a page's nextCursor unchanged".to_owned(),
            )
        })
    })
    .transpose()
}

/// How a day ended for a title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DayOutcomeView {
    /// Something of it arrived.
    Imported,
    /// Only better copies of what it held arrived.
    Upgraded,
    /// Copies were tried, nothing arrived that day or since, and cider still
    /// searches for it.
    Looking,
    /// As `looking`, for a title cider no longer searches for.
    GotNothing,
    /// Copies were tried and nothing arrived that day, but something did on a
    /// later one.
    ArrivedLater,
}

/// Copies of a title that failed for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TriedReasonView {
    /// The reason (download-client text, sanitised on write).
    pub reason: String,
    /// How many copies.
    #[schema(minimum = 1)]
    pub copies: u32,
}

/// One library title on one of the server's local days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TitleDayView {
    /// The row's unique position; also the cursor that pages past it.
    pub key: String,
    /// The day, `YYYY-MM-DD`.
    pub day: String,
    /// The library of the title.
    pub media_type: ActivityMediaView,
    /// The movie, series or album id.
    pub title_id: i64,
    /// Its title.
    pub title: String,
    /// The album's artist.
    #[schema(required = true)]
    pub artist: Option<String>,
    /// The episode, when the day was about exactly one.
    #[schema(required = true)]
    pub episode_id: Option<i64>,
    /// The season, for one episode or several of one season.
    #[schema(required = true)]
    pub season_number: Option<i64>,
    /// The episode number, for one episode.
    #[schema(required = true)]
    pub episode_number: Option<i64>,
    /// The episode's title, for one episode that has a non-empty one.
    #[schema(required = true)]
    pub episode_title: Option<String>,
    /// How the day ended.
    pub outcome: DayOutcomeView,
    /// How many episodes or tracks arrived; 1 for a movie, 0 when nothing did.
    pub count: u32,
    /// The copies that failed: all of the day's when nothing arrived, else those
    /// before the last arrival.
    pub copies: u32,
    /// Why they failed, newest first; empty on a day something arrived.
    pub reasons: Vec<TriedReasonView>,
}

/// One newest-first page of the activity timeline by title and day.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TitleDaysPage {
    /// Up to `limit` rows, newest first.
    pub items: Vec<TitleDayView>,
    /// Pass back as `cursor` for the next, older page; `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Query string for the read by title and day.
#[derive(Debug, Deserialize)]
pub struct DaysQuery {
    /// A previous page's `nextCursor`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size, clamped to `1..=50`.
    #[serde(default)]
    pub limit: Option<i64>,
    /// `imported` or `failed`; every day when absent.
    #[serde(default)]
    pub show: Option<String>,
}

/// `GET /api/activity/days` — what arrived or failed, one row per title and day.
#[utoipa::path(
    get,
    path = "/api/activity/days",
    tag = "activity",
    operation_id = "listActivityDays",
    params(
        ("cursor" = Option<String>, Query, description = "A previous page's nextCursor; returns older rows"),
        ("limit" = Option<i64>, Query, description = "Page size, clamped to 1..=50 (default 25)"),
        ("show" = Option<String>, Query, description = "Only the days something arrived (imported), or only the days of failures nothing of the title has arrived on or after (failed)")
    ),
    responses(
        (status = 200, description = "One newest-first page of titles by day. A failure of a title the library no longer holds is not listed", body = TitleDaysPage),
        (status = 400, description = "A malformed cursor, or a show the read does not serve"),
        (status = 401, description = "The request is unauthenticated")
    ),
    security(("api_key" = []))
)]
pub async fn list_activity_days(
    State(storage): State<Storage>,
    query: AppQuery<DaysQuery>,
) -> Result<Json<TitleDaysPage>, CiderError> {
    let query = query.into_inner();
    let before = cursor(query.cursor.as_deref())?;
    let show = match query.show.as_deref() {
        None => DayShow::All,
        Some("imported") => DayShow::Arrived,
        Some("failed") => DayShow::WithoutArrival,
        Some(_other) => {
            return Err(CiderError::BadRequest(
                "unknown show; expected imported or failed".to_owned(),
            ));
        }
    };
    let now = time::now_whole_second();
    let page = storage
        .activity()
        .days(
            show,
            before,
            query.limit.unwrap_or(DEFAULT_LIMIT),
            time::day_offset(now),
        )
        .await?;
    let without: Vec<_> = page
        .items
        .iter()
        .filter(|day| got_nothing_since(day))
        .map(target_of)
        .collect();
    let wanted = library_state::still_wanted(&storage, &without, now).await?;
    Ok(Json(TitleDaysPage {
        items: page
            .items
            .into_iter()
            .map(|day| {
                let is_wanted = wanted.contains(&target_of(&day));
                TitleDayView::of(day, is_wanted)
            })
            .collect(),
        next_cursor: page.next.map(|cursor| cursor.to_string()),
    }))
}

const fn got_nothing_since(day: &TitleDay) -> bool {
    matches!(
        day.outcome,
        DayOutcome::Without {
            arrived_later: false,
            ..
        }
    )
}

fn target_of(day: &TitleDay) -> (GrabTargetKind, i64) {
    (day.title.media.into(), day.title.id)
}

impl TitleDayView {
    fn of(day: TitleDay, is_wanted: bool) -> Self {
        let (episode_id, season_number, episode_number, episode_title) = match day.title.about {
            DayAbout::Title => (None, None, None, None),
            DayAbout::Season(season) => (None, Some(season), None, None),
            DayAbout::Episode {
                id,
                season,
                number,
                title,
            } => (Some(id), Some(season), Some(number), title),
        };
        let (outcome, count, copies, reasons) = match day.outcome {
            DayOutcome::Arrived {
                first_copy,
                count,
                failed_copies,
            } => {
                let outcome = if first_copy {
                    DayOutcomeView::Imported
                } else {
                    DayOutcomeView::Upgraded
                };
                (outcome, count.get(), failed_copies, Vec::new())
            }
            DayOutcome::Without {
                arrived_later,
                tried,
            } => {
                let outcome = match (arrived_later, is_wanted) {
                    (true, _) => DayOutcomeView::ArrivedLater,
                    (false, true) => DayOutcomeView::Looking,
                    (false, false) => DayOutcomeView::GotNothing,
                };
                let copies = tried.iter().map(|tried| tried.copies.get()).sum();
                (
                    outcome,
                    0,
                    copies,
                    tried.into_iter().map(Into::into).collect(),
                )
            }
        };
        Self {
            key: day.cursor.to_string(),
            day: day.day.to_string(),
            media_type: day.title.media.into(),
            title_id: day.title.id,
            title: day.title.title,
            artist: day.title.artist,
            episode_id,
            season_number,
            episode_number,
            episode_title,
            outcome,
            count,
            copies,
            reasons,
        }
    }
}

impl From<TriedReason> for TriedReasonView {
    fn from(tried: TriedReason) -> Self {
        Self {
            reason: tried.reason,
            copies: tried.copies.get(),
        }
    }
}

fn page_view(rows: ActivityRows) -> Result<ActivityPage, CiderError> {
    Ok(ActivityPage {
        items: rows
            .items
            .into_iter()
            .map(ActivityEntryView::try_from)
            .collect::<Result<_, _>>()?,
        next_cursor: rows.next.map(|cursor| cursor.to_string()),
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::router::test_harness::{auth, authed_router};

    #[tokio::test]
    async fn a_malformed_limit_answers_the_error_envelope() {
        let (app, key, storage, _dir) = authed_router().await;
        let (name, value) = auth(&key);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/activity?limit=abc")
                    .header(name, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);

        assert_eq!(
            (
                StatusCode::BAD_REQUEST,
                json!({"code": "bad_request", "message": "invalid query parameters"}),
            ),
            (status, body),
            "a malformed query string answers 400 in the error envelope",
        );
        storage.close().await;
    }
}
