//! The activity timeline by title and day: what arrived of a title on one local
//! day, or how many copies of it were tried and why none came.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;

use cider_core::EpisodeHistoryKind;
use jiff::civil::Date;
use jiff::tz::Offset;
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Row as _, Sqlite};

use super::activity::{
    self, ACTIVITY_PAGE_MAX, ActivityCursor, ActivityMedia, ActivityRepo, UNION_SQL,
};
use super::convert;
use crate::error::StorageError;

const DAY_SECS: i64 = 86_400;

// A day of failures nothing of the title arrived on or after.
const WITHOUT_ARRIVAL: &str =
    "arrived_at IS NULL AND (last_arrival_day IS NULL OR last_arrival_day < day)";

/// Where a day is cut: the local time's offset from UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayOffset(i32);

impl DayOffset {
    #[must_use]
    pub const fn of(offset: Offset) -> Self {
        Self(offset.seconds())
    }

    const fn seconds(self) -> i32 {
        self.0
    }
}

/// Which days a page lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayShow {
    All,
    /// The days something of the title arrived.
    Arrived,
    /// The days of failures nothing of the title has arrived on or after.
    WithoutArrival,
}

impl DayShow {
    const fn predicate(self) -> &'static str {
        match self {
            Self::All => "TRUE",
            Self::Arrived => "arrived_at IS NOT NULL",
            Self::WithoutArrival => WITHOUT_ARRIVAL,
        }
    }
}

/// One library title on one local day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleDay {
    /// The row's position, for a later page's cursor.
    pub cursor: ActivityCursor,
    pub day: Date,
    pub title: DayTitle,
    pub outcome: DayOutcome,
}

/// The title a [`TitleDay`] is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayTitle {
    pub media: ActivityMedia,
    /// The movie, series or album id.
    pub id: i64,
    pub title: String,
    /// An album's artist.
    pub artist: Option<String>,
    pub about: DayAbout,
}

/// What of the title the day was about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DayAbout {
    /// The whole title, or more of a series than one episode or season.
    Title,
    /// One episode of the series.
    Episode {
        id: i64,
        season: i64,
        number: i64,
        /// `None` when it has none or an empty one.
        title: Option<String>,
    },
    /// Several episodes of one season, by its number.
    Season(i64),
}

/// How the day ended for the title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DayOutcome {
    /// Something of it arrived.
    Arrived {
        /// `false` when only better copies of held items came.
        first_copy: bool,
        /// How many of its episodes or tracks came; 1 for a movie.
        count: NonZeroU32,
        /// The copies that failed that day before the last arrival.
        failed_copies: u32,
    },
    /// Copies were tried and nothing came.
    Without {
        /// Whether something of the title came on a later day.
        arrived_later: bool,
        /// Why they failed, newest first and at least one, each copy counted
        /// under the reason of its newest try.
        tried: Vec<TriedReason>,
    },
}

/// Copies that failed for one reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriedReason {
    /// The reason as stored; empty when the grab ended without one.
    pub reason: String,
    pub copies: NonZeroU32,
}

/// One page of title days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleDaysPage {
    /// Newest first.
    pub items: Vec<TitleDay>,
    /// The cursor for the next, older page; `None` when this is the last.
    pub next: Option<ActivityCursor>,
}

struct Try {
    grab_id: i64,
    reason: String,
    release_id: String,
}

struct DayRow {
    cursor: ActivityCursor,
    day: i64,
    media: ActivityMedia,
    id: i64,
    title: String,
    artist: Option<String>,
    first_copy: bool,
    arrived_later: bool,
    arrived: Option<NonZeroU32>,
    lone_episode_id: Option<i64>,
    lone_season: Option<i64>,
    // Newest first.
    tries: Vec<Try>,
}

#[derive(Debug, Clone)]
struct NamedEpisode {
    id: i64,
    season: i64,
    number: i64,
    title: Option<String>,
}

impl ActivityRepo<'_> {
    /// One newest-first page of the days `show` names, older than `before` when
    /// given, each cut at `offset`. A failure of a title the library no longer
    /// holds, or of a grab made for none, is on no day. `limit` is clamped to 1
    /// through [`ACTIVITY_PAGE_MAX`]; the page names a next cursor exactly when
    /// older days remain.
    ///
    /// # Errors
    /// [`StorageError`] on a query failure or a time out of range.
    pub async fn days(
        &self,
        show: DayShow,
        before: Option<ActivityCursor>,
        limit: i64,
        offset: DayOffset,
    ) -> Result<TitleDaysPage, StorageError> {
        let limit = limit.clamp(1, ACTIVITY_PAGE_MAX);
        let mut builder = page_query(show, before, limit, offset);
        let joined = builder.build().fetch_all(self.pool.read()).await?;
        let mut rows = gather(&joined)?;
        let next = if let Ok(shown) = usize::try_from(limit)
            && shown < rows.len()
        {
            rows.truncate(shown);
            rows.last().map(|row| row.cursor)
        } else {
            None
        };
        let arrived = self.episodes(&rows).await?;
        let tried = self.episodes_grabbed(&rows).await?;
        Ok(TitleDaysPage {
            items: rows
                .into_iter()
                .map(|row| {
                    let about = row.about(&arrived, &tried);
                    row.into_title_day(about)
                })
                .collect::<Result<_, _>>()?,
            next,
        })
    }

    /// How many titles got nothing: the distinct titles of the days
    /// [`DayShow::WithoutArrival`] lists whose newest failure is at or after
    /// `since` (Unix seconds).
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn titles_without_arrival_since(
        &self,
        since: i64,
        offset: DayOffset,
    ) -> Result<u32, StorageError> {
        let mut builder =
            QueryBuilder::new("SELECT COUNT(*) FROM (SELECT DISTINCT media_type, title_id FROM (");
        push_days(&mut builder, offset);
        builder.push(") WHERE ");
        builder.push(WITHOUT_ARRIVAL);
        builder.push(" AND at >= ");
        builder.push_bind(since);
        builder.push(")");
        builder
            .build_query_scalar()
            .fetch_one(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    async fn episodes(&self, rows: &[DayRow]) -> Result<HashMap<i64, NamedEpisode>, StorageError> {
        let ids: Vec<i64> = rows.iter().filter_map(|row| row.lone_episode_id).collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT e.id, se.number AS season, e.number, NULLIF(e.title, '') AS title \
               FROM episodes e JOIN seasons se ON se.id = e.season_id WHERE e.id IN (",
        );
        push_list(&mut builder, &ids);
        let found = builder.build().fetch_all(self.pool.read()).await?;
        found
            .iter()
            .map(|row| named_episode(row).map(|episode| (episode.id, episode)))
            .collect()
    }

    // The episodes each tried grab of a series was made for.
    async fn episodes_grabbed(
        &self,
        rows: &[DayRow],
    ) -> Result<HashMap<i64, Vec<NamedEpisode>>, StorageError> {
        let grabs: Vec<i64> = rows
            .iter()
            .filter(|row| matches!(row.media, ActivityMedia::Series) && row.arrived.is_none())
            .flat_map(|row| row.tries.iter().map(|tried| tried.grab_id))
            .collect();
        if grabs.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT DISTINCT eh.grab_id, e.id, se.number AS season, e.number, \
                    NULLIF(e.title, '') AS title \
               FROM episode_history eh \
               JOIN episodes e ON e.id = eh.episode_id \
               JOIN seasons se ON se.id = e.season_id \
              WHERE eh.kind = ",
        );
        builder.push_bind(EpisodeHistoryKind::Grabbed.as_str());
        builder.push(" AND eh.grab_id IN (");
        push_list(&mut builder, &grabs);
        let found = builder.build().fetch_all(self.pool.read()).await?;
        found.iter().try_fold(
            HashMap::new(),
            |mut by_grab: HashMap<i64, Vec<NamedEpisode>>, row| {
                by_grab
                    .entry(row.try_get("grab_id")?)
                    .or_default()
                    .push(named_episode(row)?);
                Ok(by_grab)
            },
        )
    }
}

impl DayRow {
    fn about(
        &self,
        arrived: &HashMap<i64, NamedEpisode>,
        tried: &HashMap<i64, Vec<NamedEpisode>>,
    ) -> DayAbout {
        if self.arrived.is_some() {
            return self
                .lone_episode_id
                .and_then(|id| arrived.get(&id))
                .map(|episode| episode.clone().into())
                .or_else(|| self.lone_season.map(DayAbout::Season))
                .unwrap_or(DayAbout::Title);
        }
        // A grab whose episodes are not recorded may have been for any of them.
        let covered: Option<Vec<&NamedEpisode>> = self
            .tries
            .iter()
            .map(|attempt| tried.get(&attempt.grab_id))
            .collect::<Option<Vec<_>>>()
            .map(|grabs| grabs.into_iter().flatten().collect());
        match covered.as_deref() {
            Some([first, rest @ ..]) if rest.iter().all(|other| other.id == first.id) => {
                (*first).clone().into()
            }
            Some([first, rest @ ..]) if rest.iter().all(|other| other.season == first.season) => {
                DayAbout::Season(first.season)
            }
            _ => DayAbout::Title,
        }
    }

    fn into_title_day(self, about: DayAbout) -> Result<TitleDay, StorageError> {
        let start = convert::unix_to_datetime(self.day * DAY_SECS, "activity day")?;
        let tried = copies_by_reason(&self.tries);
        Ok(TitleDay {
            cursor: self.cursor,
            day: Offset::UTC.to_datetime(start).date(),
            title: DayTitle {
                media: self.media,
                id: self.id,
                title: self.title,
                artist: self.artist,
                about,
            },
            outcome: match self.arrived {
                Some(count) => DayOutcome::Arrived {
                    first_copy: self.first_copy,
                    count,
                    failed_copies: tried.iter().map(|reason| reason.copies.get()).sum(),
                },
                None => DayOutcome::Without {
                    arrived_later: self.arrived_later,
                    tried,
                },
            },
        })
    }
}

impl From<NamedEpisode> for DayAbout {
    fn from(episode: NamedEpisode) -> Self {
        Self::Episode {
            id: episode.id,
            season: episode.season,
            number: episode.number,
            title: episode.title,
        }
    }
}

fn copies_by_reason(newest_first: &[Try]) -> Vec<TriedReason> {
    let mut seen = HashSet::new();
    let mut reasons: Vec<(&str, u32)> = Vec::new();
    for attempt in newest_first
        .iter()
        .filter(|attempt| seen.insert(attempt.release_id.as_str()))
    {
        match reasons
            .iter_mut()
            .find(|(reason, _copies)| *reason == attempt.reason)
        {
            Some((_reason, copies)) => *copies += 1,
            None => reasons.push((&attempt.reason, 1)),
        }
    }
    reasons
        .into_iter()
        .filter_map(|(reason, copies)| {
            NonZeroU32::new(copies).map(|copies| TriedReason {
                reason: reason.to_owned(),
                copies,
            })
        })
        .collect()
}

// Every title and day an import or a failure of it is on, with the last day of
// the title anything arrived.
fn push_days(builder: &mut QueryBuilder<Sqlite>, offset: DayOffset) {
    builder.push(
        "SELECT *, MAX(day) FILTER (WHERE arrived_at IS NOT NULL) \
                     OVER (PARTITION BY media_type, title_id) AS last_arrival_day \
           FROM (SELECT media_type, title_id, MAX(title) AS title, MAX(artist) AS artist, ",
    );
    push_day_of(builder, "at", offset);
    builder.push(
        " AS day, MAX(at) AS at, \
                  MAX(at) FILTER (WHERE kind <> 'failed') AS arrived_at, \
                  MAX(kind = 'imported') AS first_copy \
             FROM (",
    );
    builder.push(UNION_SQL);
    builder.push(
        ") WHERE kind IN ('imported', 'upgraded', 'failed') AND title_id IS NOT NULL \
            GROUP BY media_type, title_id, day)",
    );
}

// The number of the local day the Unix seconds of `column` fall on.
pub(super) fn push_day_of(
    builder: &mut QueryBuilder<Sqlite>,
    column: &'static str,
    offset: DayOffset,
) {
    builder.push("(");
    builder.push(column);
    builder.push(" + ");
    builder.push_bind(offset.seconds());
    builder.push(") / ");
    builder.push_bind(DAY_SECS);
}

fn page_query(
    show: DayShow,
    before: Option<ActivityCursor>,
    limit: i64,
    offset: DayOffset,
) -> QueryBuilder<Sqlite> {
    let mut builder = QueryBuilder::new(
        "WITH page AS MATERIALIZED ( \
           SELECT *, CASE media_type WHEN 'movie' THEN 1 WHEN 'series' THEN 2 ELSE 3 END \
                       AS media_rank \
             FROM (",
    );
    push_days(&mut builder, offset);
    builder.push(") WHERE ");
    builder.push(show.predicate());
    if let Some(cursor) = before {
        builder.push(" AND (at, media_rank, title_id) < (");
        builder.push_bind(cursor.at);
        builder.push(", ");
        builder.push_bind(cursor.source);
        builder.push(", ");
        builder.push_bind(cursor.id);
        builder.push(")");
    }
    builder.push(" ORDER BY at DESC, media_rank DESC, title_id DESC LIMIT ");
    builder.push_bind(limit + 1);
    builder.push(
        ") SELECT page.*, page.last_arrival_day > page.day AS arrived_later, \
                  arrived.items, arrived.lone_episode_id, arrived.lone_season, \
                  failed.id AS grab_id, failed.reason, grabbed.release_id \
             FROM page \
             LEFT JOIN (",
    );
    push_arrived_items(&mut builder, offset);
    builder.push(
        ") arrived ON arrived.media_type = page.media_type \
                  AND arrived.title_id = page.title_id AND arrived.day = page.day \
             LEFT JOIN (SELECT id, at, media_type, title_id, reason, ",
    );
    push_day_of(&mut builder, "at", offset);
    builder.push(" AS day FROM (");
    builder.push(UNION_SQL);
    builder.push(
        ") WHERE kind = 'failed') failed \
                   ON failed.media_type = page.media_type AND failed.title_id = page.title_id \
                  AND failed.day = page.day \
                  AND (page.arrived_at IS NULL OR failed.at <= page.arrived_at) \
             LEFT JOIN grab_history grabbed ON grabbed.id = failed.id \
            ORDER BY page.at DESC, page.media_rank DESC, page.title_id DESC, \
                     failed.at DESC, failed.id DESC",
    );
    builder
}

// The distinct episodes and tracks behind the page's arrivals, which the
// timeline counts per second and not per day.
fn push_arrived_items(builder: &mut QueryBuilder<Sqlite>, offset: DayOffset) {
    builder.push(
        "SELECT p.media_type, p.title_id, p.day, COUNT(DISTINCT eh.episode_id) AS items, \
                CASE WHEN COUNT(DISTINCT eh.episode_id) = 1 THEN MAX(eh.episode_id) END \
                  AS lone_episode_id, \
                CASE WHEN COUNT(DISTINCT se.number) = 1 THEN MAX(se.number) END \
                  AS lone_season \
           FROM page p \
           JOIN episodes e ON e.series_id = p.title_id \
           JOIN seasons se ON se.id = e.season_id \
           JOIN episode_history eh ON eh.episode_id = e.id \
          WHERE p.media_type = 'series' AND eh.kind IN ('imported', 'upgraded') AND p.day = ",
    );
    push_day_of(builder, "eh.created_at", offset);
    builder.push(
        " GROUP BY p.title_id, p.day \
         UNION ALL \
         SELECT p.media_type, p.title_id, p.day, COUNT(DISTINCT th.track_id), NULL, NULL \
           FROM page p \
           JOIN tracks t ON t.album_id = p.title_id \
           JOIN track_history th ON th.track_id = t.id \
          WHERE p.media_type = 'album' AND th.kind IN ('imported', 'upgraded') AND p.day = ",
    );
    push_day_of(builder, "th.created_at", offset);
    builder.push(" GROUP BY p.title_id, p.day");
}

fn push_list(builder: &mut QueryBuilder<Sqlite>, ids: &[i64]) {
    let mut list = builder.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    list.push_unseparated(")");
}

fn named_episode(row: &SqliteRow) -> Result<NamedEpisode, StorageError> {
    Ok(NamedEpisode {
        id: row.try_get("id")?,
        season: row.try_get("season")?,
        number: row.try_get("number")?,
        title: row.try_get("title")?,
    })
}

// The page's days, each once with its tries: a day has a joined row per try.
fn gather(joined: &[SqliteRow]) -> Result<Vec<DayRow>, StorageError> {
    let mut days: Vec<DayRow> = Vec::new();
    for row in joined {
        let cursor = ActivityCursor {
            at: row.try_get("at")?,
            source: row.try_get("media_rank")?,
            id: row.try_get("title_id")?,
        };
        if days.last().is_none_or(|day| day.cursor != cursor) {
            days.push(day_row(row, cursor)?);
        }
        let attempt = attempt(row)?;
        if let Some(day) = days.last_mut() {
            day.tries.extend(attempt);
        }
    }
    Ok(days)
}

fn day_row(row: &SqliteRow, cursor: ActivityCursor) -> Result<DayRow, StorageError> {
    let media: String = row.try_get("media_type")?;
    let media = ActivityMedia::parse(&media)
        .ok_or_else(|| activity::malformed(&format!("media {media:?}")))?;
    let arrived_at: Option<i64> = row.try_get("arrived_at")?;
    let items: Option<u32> = row.try_get("items")?;
    Ok(DayRow {
        cursor,
        day: row.try_get("day")?,
        media,
        id: cursor.id,
        title: row.try_get("title")?,
        artist: row.try_get("artist")?,
        first_copy: row.try_get("first_copy")?,
        arrived_later: row
            .try_get::<Option<bool>, _>("arrived_later")?
            .unwrap_or(false),
        // A movie arrives whole.
        arrived: arrived_at.map(|_at| items.and_then(NonZeroU32::new).unwrap_or(NonZeroU32::MIN)),
        lone_episode_id: row.try_get("lone_episode_id")?,
        lone_season: row.try_get("lone_season")?,
        tries: Vec::new(),
    })
}

fn attempt(row: &SqliteRow) -> Result<Option<Try>, StorageError> {
    let grab_id: Option<i64> = row.try_get("grab_id")?;
    grab_id
        .map(|grab_id| {
            Ok(Try {
                grab_id,
                reason: row
                    .try_get::<Option<String>, _>("reason")?
                    .unwrap_or_default(),
                release_id: row.try_get("release_id")?,
            })
        })
        .transpose()
}
