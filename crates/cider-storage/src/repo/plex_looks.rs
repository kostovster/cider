//! What cider did to the albums in Plex: the genres it wrote, the entry it wrote
//! them into, and when each album is looked at again.

use cider_core::{Genre, MbId, VARIOUS_ARTISTS_MBID};
use jiff::Timestamp;

use super::album::genres;
use super::convert::{
    datetime_to_unix, i64_to_u32, str_to_mb_opt, unix_to_datetime, unix_to_datetime_opt,
};
use crate::error::StorageError;
use crate::pool::Pool;

/// What cider last left an album as in Plex.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlexLook {
    /// Plex's id of the album's entry; `None` when Plex showed none.
    pub entry: Option<String>,
    /// What cider last wrote into that entry's genres; `None` when nothing.
    pub genre: Option<Vec<Genre>>,
    /// What cider last wrote into that entry's styles; `None` when nothing.
    pub style: Option<Vec<Genre>>,
    /// Whether cider put up that entry's cover.
    pub cover_put_up: bool,
    /// When covers were last sought for that entry and none was sharper.
    pub covers_sought_at: Option<Timestamp>,
}

/// An album to look at in Plex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueLook {
    pub album_id: i64,
    pub release_group: Option<MbId>,
    /// The genres picked for it; empty when it has none.
    pub genres: Vec<Genre>,
    /// How the last look left it; `None` before the first.
    pub last: Option<PlexLook>,
    /// How often it was looked at since its files, their place or its genres
    /// last changed.
    pub asked: u32,
    /// When a file of it was last imported or moved.
    pub changed_at: Timestamp,
    seen: String,
}

/// The times that decide which albums are due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LooksDue {
    pub now: Timestamp,
    /// An album a file of which was imported or moved after this waits.
    pub settled_before: Timestamp,
    /// An album whose genre votes were never read waits until cider has kept
    /// votes since before this.
    pub unvoted_since: Timestamp,
}

/// Persistence for `plex_looks`.
#[derive(Debug)]
pub struct PlexLookRepo<'a> {
    pool: &'a Pool,
}

impl<'a> PlexLookRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// The albums holding files to look at in Plex, `limit` at most: those never
    /// looked at first, then the longest overdue. An album whose genres are to
    /// be picked over newer votes waits for the pick.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn due(&self, when: LooksDue, limit: u32) -> Result<Vec<DueLook>, StorageError> {
        let now = datetime_to_unix(when.now);
        let settled_before = datetime_to_unix(when.settled_before);
        let unvoted_since = datetime_to_unix(when.unvoted_since);
        super::with_sql!(sqlx::query {
            r#"WITH held AS ("# + FILES_OF_ALBUMS + r#"),
               moved AS (
                   SELECT subject_id AS album_id, max(at) AS at FROM activity_event
                    WHERE subject_kind = 'album' AND kind = 'copy_settled' AND reason = 'moved'
                    GROUP BY subject_id
               ),
               votes_kept AS (
                   SELECT unixepoch(installed_on) AS since FROM _sqlx_migrations WHERE version = 141
               ),
               album AS (
                   SELECT a.id, a.mb_id, COALESCE(a.genres, '[]') AS genres,
                          held.files || ' ' || COALESCE(moved.at, '') || ' ' || COALESCE(a.genres, '')
                              AS seen,
                          max(held.newest, COALESCE(moved.at, 0)) AS changed_at
                     FROM held
                     JOIN albums a ON a.id = held.album_id
                     JOIN artists r ON r.id = a.artist_id
                     CROSS JOIN votes_kept
                     LEFT JOIN moved ON moved.album_id = a.id
                    WHERE substr(a.genres_picked_over, instr(a.genres_picked_over, ' ') + 1)
                              = COALESCE(a.genre_votes, '')
                      AND (a.genre_votes IS NOT NULL
                           OR votes_kept.since <= ?3
                           OR (a.left_out_of_discography = 0
                               AND r.mb_id IS NOT ?4
                               AND votes_kept.since <= r.discography_checked_at))
               )
               SELECT album.id AS "album_id!: i64", album.mb_id AS "mb_id?: String",
                      album.genres AS "genres!: String", album.seen AS "seen!: String",
                      album.changed_at AS "changed_at!: i64",
                      look.entry AS "entry?: String",
                      look.genre_written AS "genre_written?: String",
                      look.style_written AS "style_written?: String",
                      look.cover_put_up AS "cover_put_up?: bool",
                      look.covers_sought_at AS "covers_sought_at?: i64",
                      CASE WHEN look.seen = album.seen THEN look.asked ELSE 0 END AS "asked!: i64"
                 FROM album LEFT JOIN plex_looks look ON look.album_id = album.id
                WHERE album.changed_at <= ?2
                  AND (look.album_id IS NULL OR look.seen <> album.seen OR look.next_at <= ?1)
                ORDER BY COALESCE(look.next_at, 0), album.id
                LIMIT ?5"#,
            now,
            settled_before,
            unvoted_since,
            VARIOUS_ARTISTS_MBID,
            limit,
        })
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            // NULL only without a row, before the first look.
            let last = row
                .cover_put_up
                .map(|cover_put_up| {
                    Ok::<_, StorageError>(PlexLook {
                        entry: row.entry,
                        genre: written(row.genre_written.as_deref())?,
                        style: written(row.style_written.as_deref())?,
                        cover_put_up,
                        covers_sought_at: unix_to_datetime_opt(
                            row.covers_sought_at,
                            "covers_sought_at",
                        )?,
                    })
                })
                .transpose()?;
            Ok(DueLook {
                album_id: row.album_id,
                release_group: str_to_mb_opt(row.mb_id)?,
                genres: genres::names(&row.genres)?,
                last,
                asked: i64_to_u32(row.asked, "asked")?,
                changed_at: unix_to_datetime(row.changed_at, "changed_at")?,
                seen: row.seen,
            })
        })
        .collect()
    }

    /// Record that `album`, as it was read, was looked at and left as `look`; it
    /// is due again at `next_at`, or once it changes. An album gone since is left
    /// alone.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the genres cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn record(
        &self,
        album: &DueLook,
        look: &PlexLook,
        next_at: Timestamp,
    ) -> Result<(), StorageError> {
        let genre = look.genre.as_deref().map(stored).transpose()?;
        let style = look.style.as_deref().map(stored).transpose()?;
        let covers_sought_at = look.covers_sought_at.map(datetime_to_unix);
        let asked = album.asked.saturating_add(1);
        let next_at = datetime_to_unix(next_at);
        sqlx::query!(
            "INSERT INTO plex_looks
                 (album_id, entry, genre_written, style_written, cover_put_up, covers_sought_at,
                  seen, asked, next_at)
             SELECT id, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9 FROM albums WHERE id = ?1
             ON CONFLICT (album_id) DO UPDATE
                SET entry = excluded.entry, genre_written = excluded.genre_written,
                    style_written = excluded.style_written, cover_put_up = excluded.cover_put_up,
                    covers_sought_at = excluded.covers_sought_at, seen = excluded.seen,
                    asked = excluded.asked, next_at = excluded.next_at",
            album.album_id,
            look.entry,
            genre,
            style,
            look.cover_put_up,
            covers_sought_at,
            album.seen,
            asked,
            next_at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }
}

fn written(stored: Option<&str>) -> Result<Option<Vec<Genre>>, StorageError> {
    stored.map(genres::names).transpose()
}

fn stored(written: &[Genre]) -> Result<String, StorageError> {
    let names: Vec<&str> = written.iter().map(Genre::name).collect();
    Ok(serde_json::to_string(&names)?)
}
