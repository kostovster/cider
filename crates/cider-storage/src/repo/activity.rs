//! The activity timeline: what cider grabbed, imported, upgraded, failed,
//! deleted and stopped watching, newest first, one page at a time.
//!
//! A read-only UNION over the tables that already record those events — no
//! table of its own and no second write anywhere.
//!
//! A page is cut by the keyset (time, source rank, id), newest
//! first. Ids repeat across tables and many rows share a second, so all three
//! parts are needed for a cursor that never skips or repeats a row.
//!
//! The operator's whole-title delete (a movie, series or artist) cascades the
//! title's history away, its `deleted` rows included, and leaves no other
//! record, so it shows no entry.
//!
//! An index on the time columns
//! cannot serve an ORDER BY over a grouped UNION, so none is added.

use std::fmt;

use cider_core::{
    EpisodeHistoryKind, GrabStatus, GrabTargetKind, MovieHistoryKind, TrackHistoryKind,
};
use sqlx::{QueryBuilder, Row as _, Sqlite};

use crate::error::StorageError;
use crate::pool::Pool;

/// The largest page [`ActivityRepo::page`] returns.
pub const ACTIVITY_PAGE_MAX: i64 = 50;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityKind {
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
    /// cider stopped watching an item once its import reached the quality
    /// cutoff.
    AutoUnmonitored,
}

impl ActivityKind {
    /// Every kind the timeline shows.
    pub const ALL: [Self; 6] = [
        Self::Grabbed,
        Self::Imported,
        Self::Upgraded,
        Self::Failed,
        Self::Deleted,
        Self::AutoUnmonitored,
    ];

    /// The kind's code, as stored in the source tables.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grabbed => "grabbed",
            Self::Imported => "imported",
            Self::Upgraded => "upgraded",
            Self::Failed => "failed",
            Self::Deleted => "deleted",
            Self::AutoUnmonitored => "auto_unmonitored",
        }
    }

    /// Parse a kind code; `None` for anything the timeline does not show.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == code)
    }
}

/// The library an entry belongs to, by the title it links to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityMedia {
    Movie,
    /// A series (an episode or season entry links to its series).
    Series,
    Album,
}

impl ActivityMedia {
    /// Every media type.
    pub const ALL: [Self; 3] = [Self::Movie, Self::Series, Self::Album];

    /// The media code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "series",
            Self::Album => "album",
        }
    }

    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|media| media.as_str() == code)
    }
}

impl From<ActivityMedia> for GrabTargetKind {
    fn from(media: ActivityMedia) -> Self {
        match media {
            ActivityMedia::Movie => Self::Movie,
            ActivityMedia::Series => Self::Series,
            ActivityMedia::Album => Self::Album,
        }
    }
}

// The source ranks the arms write, in tie-break order: 0 grab, 1 movie, 2
// episode, 3 track, 4 activity event, 5 cleanup run, 6 failed grab.
const SOURCE_RANKS: std::ops::RangeInclusive<i64> = 0..=6;

/// An entry's position in the timeline: its time, source rank and id. Its text
/// form `<time>.<source>.<id>` is the opaque page cursor clients pass back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityCursor {
    pub(super) at: i64,
    pub(super) source: i64,
    pub(super) id: i64,
}

impl ActivityCursor {
    /// Parse a cursor's text form; `None` unless it is three integers joined by
    /// dots with a known source rank.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let at = parts.next()?.parse().ok()?;
        let source = parts.next()?.parse().ok()?;
        let id = parts.next()?.parse().ok()?;
        if parts.next().is_some() || !SOURCE_RANKS.contains(&source) {
            return None;
        }
        Some(Self { at, source, id })
    }
}

impl fmt::Display for ActivityCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.at, self.source, self.id)
    }
}

/// One or more kinds a page is narrowed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityKinds(Vec<ActivityKind>);

impl ActivityKinds {
    /// The given kinds; `None` when there are none.
    #[must_use]
    pub fn new(kinds: Vec<ActivityKind>) -> Option<Self> {
        (!kinds.is_empty()).then_some(Self(kinds))
    }
}

/// What a page is narrowed to; the default is every media type and kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityFilter {
    /// Only entries that link to this kind of title. Untargeted grabs have
    /// none and drop out under any media filter.
    pub media: Option<ActivityMedia>,
    /// Only entries of these kinds; `None` for every kind.
    pub kinds: Option<ActivityKinds>,
}

/// One timeline entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityRecord {
    /// The entry's position, for a later page's cursor.
    pub cursor: ActivityCursor,
    /// When it happened, Unix seconds.
    pub at: i64,
    /// What happened.
    pub kind: ActivityKind,
    /// The library of the title it links to; `None` for a grab with no title.
    pub media: Option<ActivityMedia>,
    /// The movie, series or album id it links to.
    pub title_id: Option<i64>,
    /// The episode, when the entry is about exactly one.
    pub episode_id: Option<i64>,
    /// The movie, series or album title; a grab with no title has its release.
    pub title: String,
    /// The album's artist.
    pub artist: Option<String>,
    /// The season, for one episode or a season.
    pub season_number: Option<i64>,
    /// The episode number, for one episode.
    pub episode_number: Option<i64>,
    /// The episode's title, for one episode that has a non-empty one.
    pub episode_title: Option<String>,
    /// How many episodes or tracks a grouped entry covers; 1 otherwise.
    pub count: i64,
    /// The release, for a grab or a failure.
    pub release: Option<String>,
    /// Why: a failure's reason, or an auto-unmonitor's reason code.
    pub reason: Option<String>,
}

/// One page of the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityPage {
    /// Up to the requested number of entries, newest first.
    pub items: Vec<ActivityRecord>,
    /// The cursor for the next, older page; `None` when this is the last.
    pub next: Option<ActivityCursor>,
}

/// What cider's downloads brought into the library, each title once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrivals {
    /// Newest arrival first.
    pub movies: Vec<ArrivedMovie>,
    /// Newest arrival first.
    pub series: Vec<ArrivedSeries>,
    pub albums: u32,
}

/// A movie that arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrivedMovie {
    pub movie_id: i64,
    pub title: String,
    pub poster_url: Option<String>,
    /// When it last arrived, Unix seconds.
    pub arrived_at: i64,
}

/// A series with an episode that arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrivedSeries {
    pub series_id: i64,
    pub title: String,
    pub poster_url: Option<String>,
    pub episodes: ArrivedEpisodes,
}

/// Which episodes of a series arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrivedEpisodes {
    One {
        episode_id: i64,
        season_number: u16,
        number: u16,
    },
    /// How many, at least two.
    Several(u32),
}

// Every arm projects the same columns in this order: `at, source_rank, id,
// kind, media_type, title_id, episode_id, title, artist, season_number,
// episode_number, episode_title, item_count, release, reason`.
// Every grab that failed for a download outcome (a `finished_at`, which a title delete's retirement leaves NULL) is also a `failed` entry.
pub(super) const UNION_SQL: &str = "\
    WITH titled_grabs AS ( \
      SELECT gh.id, gh.grabbed_at, gh.finished_at, gh.status, gh.failure_reason, \
             CASE WHEN m.id IS NOT NULL THEN 'movie' \
                  WHEN s.id IS NOT NULL THEN 'series' \
                  WHEN al.id IS NOT NULL THEN 'album' END AS media_type, \
             COALESCE(m.id, s.id, al.id) AS title_id, \
             COALESCE(m.title, s.title, al.title, gh.title) AS title, ar.name AS artist, \
             gh.title AS release \
        FROM grab_history gh \
        LEFT JOIN movies m ON m.id = gh.movie_id \
        LEFT JOIN series s ON s.id = gh.series_id \
        LEFT JOIN albums al ON al.id = gh.album_id \
        LEFT JOIN artists ar ON ar.id = al.artist_id) \
    SELECT g.grabbed_at AS at, 0 AS source_rank, g.id AS id, 'grabbed' AS kind, \
           g.media_type, g.title_id, NULL AS episode_id, g.title, g.artist, \
           NULL AS season_number, NULL AS episode_number, NULL AS episode_title, \
           1 AS item_count, g.release, NULL AS reason \
      FROM titled_grabs g \
    UNION ALL \
    SELECT g.finished_at, 6, g.id, 'failed', g.media_type, g.title_id, NULL, g.title, \
           g.artist, NULL, NULL, NULL, 1, g.release, g.failure_reason \
      FROM titled_grabs g \
     WHERE g.status = 'failed' AND g.finished_at IS NOT NULL \
    UNION ALL \
    SELECT mh.created_at, 1, mh.id, mh.event, 'movie', m.id, NULL, m.title, NULL, \
           NULL, NULL, NULL, 1, NULL, NULL \
      FROM movie_history mh \
      JOIN movies m ON m.id = mh.movie_id \
     WHERE mh.event IN ('imported', 'upgraded', 'deleted') \
    UNION ALL \
    SELECT eh.created_at, 2, MAX(eh.id), eh.kind, 'series', s.id, \
           CASE WHEN COUNT(DISTINCT eh.episode_id) = 1 THEN MAX(eh.episode_id) END, \
           s.title, NULL, \
           CASE WHEN COUNT(DISTINCT eh.episode_id) = 1 THEN MAX(se.number) END, \
           CASE WHEN COUNT(DISTINCT eh.episode_id) = 1 THEN MAX(e.number) END, \
           CASE WHEN COUNT(DISTINCT eh.episode_id) = 1 THEN NULLIF(MAX(e.title), '') END, \
           COUNT(DISTINCT eh.episode_id), NULL, NULL \
      FROM episode_history eh \
      JOIN episodes e ON e.id = eh.episode_id \
      JOIN seasons se ON se.id = e.season_id \
      JOIN series s ON s.id = e.series_id \
     WHERE eh.kind IN ('imported', 'upgraded', 'deleted') \
     GROUP BY s.id, eh.kind, eh.created_at \
    UNION ALL \
    SELECT th.created_at, 3, MAX(th.id), th.kind, 'album', al.id, NULL, al.title, ar.name, \
           NULL, NULL, NULL, COUNT(DISTINCT th.track_id), NULL, NULL \
      FROM track_history th \
      JOIN tracks t ON t.id = th.track_id \
      JOIN albums al ON al.id = t.album_id \
      JOIN artists ar ON ar.id = al.artist_id \
     WHERE th.kind IN ('imported', 'upgraded', 'deleted') \
     GROUP BY al.id, th.kind, th.created_at \
    UNION ALL \
    SELECT ae.at, 4, ae.id, ae.kind, 'movie', m.id, NULL, m.title, NULL, NULL, NULL, \
           NULL, 1, NULL, ae.reason \
      FROM activity_event ae \
      JOIN movies m ON m.id = ae.subject_id \
     WHERE ae.kind = 'auto_unmonitored' AND ae.subject_kind = 'movie' \
    UNION ALL \
    SELECT ae.at, 4, ae.id, ae.kind, 'series', s.id, e.id, s.title, NULL, se.number, \
           e.number, NULLIF(e.title, ''), 1, NULL, ae.reason \
      FROM activity_event ae \
      JOIN episodes e ON e.id = ae.subject_id \
      JOIN seasons se ON se.id = e.season_id \
      JOIN series s ON s.id = e.series_id \
     WHERE ae.kind = 'auto_unmonitored' AND ae.subject_kind = 'episode' \
    UNION ALL \
    SELECT ae.at, 4, ae.id, ae.kind, 'series', s.id, NULL, s.title, NULL, se.number, \
           NULL, NULL, 1, NULL, ae.reason \
      FROM activity_event ae \
      JOIN seasons se ON se.id = ae.subject_id \
      JOIN series s ON s.id = se.series_id \
     WHERE ae.kind = 'auto_unmonitored' AND ae.subject_kind = 'season' \
    UNION ALL \
    SELECT ae.at, 4, ae.id, ae.kind, 'album', al.id, NULL, al.title, ar.name, NULL, \
           NULL, NULL, 1, NULL, ae.reason \
      FROM activity_event ae \
      JOIN albums al ON al.id = ae.subject_id \
      JOIN artists ar ON ar.id = al.artist_id \
     WHERE ae.kind = 'auto_unmonitored' AND ae.subject_kind = 'album' \
    UNION ALL \
    SELECT cr.ran_at, 5, json_extract(cm.value, '$.movie_id'), 'deleted', 'movie', NULL, \
           NULL, json_extract(cm.value, '$.title'), NULL, NULL, NULL, NULL, 1, NULL, NULL \
      FROM cleanup_runs cr, json_each(cr.report, '$.movies') cm \
     WHERE cr.mode = 'execute'";

/// The read-only activity timeline.
pub struct ActivityRepo<'a> {
    pub(super) pool: &'a Pool,
}

impl<'a> ActivityRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// One newest-first page of entries matching `filter`, older than `before`
    /// when given. `limit` is clamped to 1 through [`ACTIVITY_PAGE_MAX`]; the page
    /// names a next cursor exactly when older entries remain. Every value binds
    /// as a parameter.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, including a row whose kind
    /// or media code the arms cannot produce.
    pub async fn page(
        &self,
        filter: ActivityFilter,
        before: Option<ActivityCursor>,
        limit: i64,
    ) -> Result<ActivityPage, StorageError> {
        let limit = limit.clamp(1, ACTIVITY_PAGE_MAX);
        let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT page.at, page.source_rank, page.id, page.kind, page.media_type, \
                    page.title_id, page.episode_id, page.title, page.artist, \
                    page.season_number, page.episode_number, page.episode_title, \
                    page.item_count, page.release, page.reason \
               FROM (SELECT * FROM (",
        );
        builder.push(UNION_SQL);
        builder.push(") WHERE 1 = 1");
        if let Some(cursor) = before {
            builder.push(" AND (at, source_rank, id) < (");
            builder.push_bind(cursor.at);
            builder.push(", ");
            builder.push_bind(cursor.source);
            builder.push(", ");
            builder.push_bind(cursor.id);
            builder.push(")");
        }
        if let Some(media) = filter.media {
            builder.push(" AND media_type = ");
            builder.push_bind(media.as_str());
        }
        if let Some(ActivityKinds(kinds)) = filter.kinds {
            builder.push(" AND kind IN (");
            let mut separated = builder.separated(", ");
            for kind in kinds {
                separated.push_bind(kind.as_str());
            }
            builder.push(")");
        }
        builder.push(" ORDER BY at DESC, source_rank DESC, id DESC LIMIT ");
        builder.push_bind(limit + 1);
        builder.push(") page ORDER BY page.at DESC, page.source_rank DESC, page.id DESC");
        let rows = builder.build().fetch_all(self.pool.read()).await?;
        let mut items = rows
            .iter()
            .map(record)
            .collect::<Result<Vec<_>, StorageError>>()?;
        let next = if i64::try_from(items.len()).unwrap_or(i64::MAX) > limit {
            items.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
            items.last().map(|item| item.cursor)
        } else {
            None
        };
        Ok(ActivityPage { items, next })
    }

    /// What arrived at or after `since` (Unix seconds): every movie, episode and
    /// album a grab brought from then on that still holds a file a grab brought.
    /// A copy picked by hand over a held one arrives when it is recorded as
    /// imported; a file the library scan adopted, a better copy of any held file
    /// and one deleted since are no arrivals.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn arrivals_since(&self, since: i64) -> Result<Arrivals, StorageError> {
        Ok(Arrivals {
            movies: self.movies_arrived(since).await?,
            series: self.series_arrived(since).await?,
            albums: self.albums_arrived(since).await?,
        })
    }

    // The file held now tells what an import brought only until a better copy
    // replaces it; from then on the grab whose span holds the import does, with
    // no better copy in that span, since that one would be what the grab brought.
    async fn movies_arrived(&self, since: i64) -> Result<Vec<ArrivedMovie>, StorageError> {
        sqlx::query_as!(
            ArrivedMovie,
            r#"SELECT m.id AS "movie_id!: i64", m.title AS "title!: String",
                      m.poster_url AS "poster_url?: String",
                      MAX(mh.created_at) AS "arrived_at!: i64"
                 FROM movie_history mh
                 JOIN movies m ON m.id = mh.movie_id
                WHERE mh.event = ?1 AND mh.created_at >= ?2
                  AND EXISTS (SELECT 1 FROM movie_files f
                               WHERE f.movie_id = m.id AND f.grab_id IS NOT NULL)
                  AND (NOT EXISTS (SELECT 1 FROM movie_history better
                                    WHERE better.movie_id = m.id AND better.event = ?3
                                      AND better.id > mh.id)
                       OR EXISTS (SELECT 1 FROM grab_history g
                                   WHERE g.movie_id = m.id AND g.status = ?4
                                     AND mh.created_at BETWEEN g.grabbed_at AND g.finished_at
                                     AND NOT EXISTS (
                                         SELECT 1 FROM movie_history better
                                          WHERE better.movie_id = m.id AND better.event = ?3
                                            AND better.id > mh.id
                                            AND better.created_at <= g.finished_at)))
                GROUP BY m.id
                ORDER BY MAX(mh.created_at) DESC, m.id DESC"#,
            MovieHistoryKind::Imported.as_str(),
            since,
            MovieHistoryKind::Upgraded.as_str(),
            GrabStatus::Imported.as_str(),
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    async fn series_arrived(&self, since: i64) -> Result<Vec<ArrivedSeries>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT s.id AS "series_id!: i64", s.title AS "title!: String",
                      s.poster_url AS "poster_url?: String",
                      COUNT(DISTINCT e.id) AS "episodes!: u32",
                      MAX(e.id) AS "episode_id!: i64",
                      MAX(se.number) AS "season_number!: u16",
                      MAX(e.number) AS "number!: u16"
                 FROM episode_history eh
                 JOIN episodes e ON e.id = eh.episode_id
                 JOIN seasons se ON se.id = e.season_id
                 JOIN series s ON s.id = e.series_id
                WHERE eh.kind = ?1 AND eh.created_at >= ?2
                  AND EXISTS (SELECT 1 FROM episode_file_episodes held
                                JOIN episode_files f ON f.id = held.episode_file_id
                               WHERE held.episode_id = e.id AND f.grab_id IS NOT NULL)
                  AND (NOT EXISTS (SELECT 1 FROM episode_history better
                                    WHERE better.episode_id = e.id AND better.kind = ?3
                                      AND better.id > eh.id)
                       OR EXISTS (SELECT 1 FROM episode_history grabbed
                                    JOIN grab_history g ON g.id = grabbed.grab_id
                                   WHERE grabbed.episode_id = e.id AND grabbed.kind = ?4
                                     AND g.status = ?5
                                     AND eh.created_at BETWEEN g.grabbed_at AND g.finished_at
                                     AND NOT EXISTS (
                                         SELECT 1 FROM episode_history better
                                          WHERE better.episode_id = e.id AND better.kind = ?3
                                            AND better.id > eh.id
                                            AND better.created_at <= g.finished_at)))
                GROUP BY s.id
                ORDER BY MAX(eh.created_at) DESC, s.id DESC"#,
            EpisodeHistoryKind::Imported.as_str(),
            since,
            EpisodeHistoryKind::Upgraded.as_str(),
            EpisodeHistoryKind::Grabbed.as_str(),
            GrabStatus::Imported.as_str(),
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| ArrivedSeries {
                series_id: row.series_id,
                title: row.title,
                poster_url: row.poster_url,
                episodes: if row.episodes == 1 {
                    ArrivedEpisodes::One {
                        episode_id: row.episode_id,
                        season_number: row.season_number,
                        number: row.number,
                    }
                } else {
                    ArrivedEpisodes::Several(row.episodes)
                },
            })
            .collect())
    }

    async fn albums_arrived(&self, since: i64) -> Result<u32, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT COUNT(DISTINCT t.album_id) AS "albums!: u32"
                 FROM track_history th
                 JOIN tracks t ON t.id = th.track_id
                WHERE th.kind = ?1 AND th.created_at >= ?2
                  AND EXISTS (SELECT 1 FROM track_files f
                               WHERE f.track_id = t.id AND f.grab_id IS NOT NULL)"#,
            TrackHistoryKind::Imported.as_str(),
            since,
        )
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
    }
}

fn record(row: &sqlx::sqlite::SqliteRow) -> Result<ActivityRecord, StorageError> {
    let kind: String = row.try_get("kind")?;
    let kind = ActivityKind::parse(&kind).ok_or_else(|| malformed(&format!("kind {kind:?}")))?;
    let media: Option<String> = row.try_get("media_type")?;
    let media = media
        .map(|code| {
            ActivityMedia::parse(&code).ok_or_else(|| malformed(&format!("media {code:?}")))
        })
        .transpose()?;
    let at: i64 = row.try_get("at")?;
    Ok(ActivityRecord {
        cursor: ActivityCursor {
            at,
            source: row.try_get("source_rank")?,
            id: row.try_get("id")?,
        },
        at,
        kind,
        media,
        title_id: row.try_get("title_id")?,
        episode_id: row.try_get("episode_id")?,
        title: row.try_get("title")?,
        artist: row.try_get("artist")?,
        season_number: row.try_get("season_number")?,
        episode_number: row.try_get("episode_number")?,
        episode_title: row.try_get("episode_title")?,
        count: row.try_get("item_count")?,
        release: row.try_get("release")?,
        reason: row.try_get("reason")?,
    })
}

// A row the arms' literals make impossible, surfaced as a query error.
pub(super) fn malformed(what: &str) -> StorageError {
    StorageError::Query {
        source: sqlx::Error::Decode(format!("unknown activity {what}").into()),
    }
}
