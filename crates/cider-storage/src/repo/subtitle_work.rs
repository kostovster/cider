//! The work on the subtitles of the library's videos: what the last look at each
//! found, and how many lack a language.

use std::collections::BTreeSet;

use cider_core::{EnglishSource, Stamp, SubtitleLanguage, SubtitlesBeside, SubtitlesInFile};

use crate::error::StorageError;
use crate::pool::Pool;

use super::convert::{i64_to_u32, str_to_subtitle_language};

/// A recorded movie or episode file, by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFile {
    Movie(i64),
    Episode(i64),
}

impl VideoFile {
    const fn movie_id(self) -> Option<i64> {
        match self {
            Self::Movie(id) => Some(id),
            Self::Episode(_) => None,
        }
    }

    const fn episode_id(self) -> Option<i64> {
        match self {
            Self::Movie(_) => None,
            Self::Episode(id) => Some(id),
        }
    }

    fn of_row(movie_id: Option<i64>, episode_id: Option<i64>) -> Result<Self, StorageError> {
        match (movie_id, episode_id) {
            (Some(id), None) => Ok(Self::Movie(id)),
            (None, Some(id)) => Ok(Self::Episode(id)),
            (None, None) | (Some(_), Some(_)) => Err(StorageError::MalformedData(
                "subtitle_work: a row names one movie file or one episode file".to_owned(),
            )),
        }
    }
}

/// A recorded video and the path it was read with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Video {
    pub file: VideoFile,
    pub path: String,
}

/// A video a look was recorded of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookedVideo {
    /// The id of its work, never given to another video.
    pub id: i64,
    pub video: Video,
    /// What the file was at the last look; `None` when that look failed.
    pub seen: Option<Stamp>,
}

/// How many videos lack one language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageCount {
    pub language: SubtitleLanguage,
    pub lacking: u32,
    /// Of those lacking it, the ones with an English text to translate.
    pub from_text: u32,
    /// Of those lacking it, the ones whose English is in the sound alone.
    pub from_sound: u32,
}

/// How far the library's videos have subtitles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCounts {
    pub videos: u32,
    /// The videos looked at, a look that failed included.
    pub looked: u32,
    /// The subtitle files of cider's own beside them.
    pub made: u32,
    /// Every language once, in the order of [`SubtitleLanguage::ALL`]; a video
    /// whose look failed counts for none.
    pub languages: Vec<LanguageCount>,
}

/// Persistence for the `subtitle_work` table. A write that answers `false` found
/// no such work: its video was deleted or replaced meanwhile.
#[derive(Debug)]
pub struct SubtitleWorkRepo<'pool> {
    pool: &'pool Pool,
}

impl<'pool> SubtitleWorkRepo<'pool> {
    #[must_use]
    pub const fn new(pool: &'pool Pool) -> Self {
        Self { pool }
    }

    /// The videos no look was recorded of, newest first, `limit` at most.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn unlooked(&self, limit: u32) -> Result<Vec<Video>, StorageError> {
        sqlx::query!(
            r#"SELECT movie_file_id AS "movie_file_id?: i64",
                      episode_file_id AS "episode_file_id?: i64", path AS "path!: String"
                 FROM (SELECT f.id AS movie_file_id, NULL AS episode_file_id, f.path AS path,
                              f.added_at AS at
                         FROM movie_files f
                        WHERE NOT EXISTS (SELECT 1 FROM subtitle_work w WHERE w.movie_file_id = f.id)
                       UNION ALL
                       SELECT NULL, f.id, f.path, f.imported_at
                         FROM episode_files f
                        WHERE NOT EXISTS (SELECT 1 FROM subtitle_work w
                                           WHERE w.episode_file_id = f.id))
                ORDER BY at DESC, path
                LIMIT ?1"#,
            limit,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            VideoFile::of_row(row.movie_file_id, row.episode_file_id).map(|file| Video {
                file,
                path: row.path,
            })
        })
        .collect()
    }

    /// Every video a look was recorded of, by path.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] when a stored stamp does not read, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn looked(&self) -> Result<Vec<LookedVideo>, StorageError> {
        sqlx::query!(
            r#"SELECT w.id AS "id!: i64", w.movie_file_id, w.episode_file_id,
                      COALESCE(mf.path, ef.path) AS "path!: String", w.seen
                 FROM subtitle_work w
                 LEFT JOIN movie_files mf ON mf.id = w.movie_file_id
                 LEFT JOIN episode_files ef ON ef.id = w.episode_file_id
                ORDER BY COALESCE(mf.path, ef.path)"#,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            Ok(LookedVideo {
                id: row.id,
                video: Video {
                    file: VideoFile::of_row(row.movie_file_id, row.episode_file_id)?,
                    path: row.path,
                },
                seen: row.seen.as_deref().map(stamp).transpose()?,
            })
        })
        .collect()
    }

    /// Record what a look at `video` found, the first one or another. What was at
    /// hand for it is forgotten and its wait ends. `false` when no such file is
    /// recorded at this path any more.
    ///
    /// Ids and paths are given out again, so a file that took both over is not
    /// told from the one looked at.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_look(
        &self,
        video: &Video,
        seen: Stamp,
        in_file: &SubtitlesInFile,
        beside: &SubtitlesBeside,
    ) -> Result<bool, StorageError> {
        let (movie_id, episode_id) = (video.file.movie_id(), video.file.episode_id());
        let seen = seen.to_string();
        let languages = codes(in_file.languages())?;
        let english = in_file.english().map(EnglishSource::as_str);
        let beside = BesideColumns::of(beside)?;
        sqlx::query!(
            "INSERT INTO subtitle_work
                 (movie_file_id, episode_file_id, seen, in_file, english, beside, english_beside,
                  own)
             SELECT ?1, ?2, ?4, ?5, ?6, ?7, ?8, ?9
              WHERE EXISTS (SELECT 1 FROM movie_files WHERE id = ?1 AND path = ?3)
                 OR EXISTS (SELECT 1 FROM episode_files WHERE id = ?2 AND path = ?3)
             ON CONFLICT DO UPDATE
                SET seen = excluded.seen, in_file = excluded.in_file, english = excluded.english,
                    beside = excluded.beside, english_beside = excluded.english_beside,
                    own = excluded.own, failures = 0, next_at = 0, script = NULL,
                    draft_language = NULL, draft = NULL",
            movie_id,
            episode_id,
            video.path,
            seen,
            languages,
            english,
            beside.others,
            beside.english_text,
            beside.own,
        )
        .execute(self.pool.write())
        .await
        .map(|done| 0 < done.rows_affected())
        .map_err(StorageError::from)
    }

    /// Record a look at `video` that failed: nothing is known of it, and nothing
    /// is at hand for it. `false` when no such file is recorded at this path any
    /// more.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_unread(&self, video: &Video) -> Result<bool, StorageError> {
        let (movie_id, episode_id) = (video.file.movie_id(), video.file.episode_id());
        sqlx::query!(
            "INSERT INTO subtitle_work (movie_file_id, episode_file_id)
             SELECT ?1, ?2
              WHERE EXISTS (SELECT 1 FROM movie_files WHERE id = ?1 AND path = ?3)
                 OR EXISTS (SELECT 1 FROM episode_files WHERE id = ?2 AND path = ?3)
             ON CONFLICT DO UPDATE
                SET seen = NULL, in_file = NULL, english = NULL, beside = NULL,
                    english_beside = NULL, own = NULL, failures = 0, next_at = 0, script = NULL,
                    draft_language = NULL, draft = NULL",
            movie_id,
            episode_id,
            video.path,
        )
        .execute(self.pool.write())
        .await
        .map(|done| 0 < done.rows_affected())
        .map_err(StorageError::from)
    }

    /// Record what lies beside a video whose last look did not fail. An English
    /// text that is new there ends its wait; the same listing as before writes
    /// nothing.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_beside(
        &self,
        id: i64,
        beside: &SubtitlesBeside,
    ) -> Result<bool, StorageError> {
        let beside = BesideColumns::of(beside)?;
        let written = sqlx::query!(
            "UPDATE subtitle_work
                SET beside = ?2, english_beside = ?3, own = ?4,
                    failures = CASE WHEN ?3 = 1 AND english_beside = 0 THEN 0 ELSE failures END,
                    next_at = CASE WHEN ?3 = 1 AND english_beside = 0 THEN 0 ELSE next_at END
              WHERE id = ?1 AND (beside, english_beside, own) IS NOT (?2, ?3, ?4)",
            id,
            beside.others,
            beside.english_text,
            beside.own,
        )
        .execute(self.pool.write())
        .await
        .map(|done| 0 < done.rows_affected())?;
        if written {
            Ok(true)
        } else {
            self.is_there(id).await
        }
    }

    /// How many videos there are, were looked at and lack each language, and how
    /// many subtitles cider made.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn counts(&self) -> Result<SubtitleCounts, StorageError> {
        let totals = sqlx::query!(
            r#"SELECT (SELECT count(*) FROM movie_files) + (SELECT count(*) FROM episode_files)
                          AS "videos!: i64",
                      (SELECT count(*) FROM subtitle_work) AS "looked!: i64",
                      (SELECT COALESCE(sum(json_array_length(own)), 0) FROM subtitle_work)
                          AS "made!: i64""#,
        )
        .fetch_one(self.pool.read())
        .await?;
        Ok(SubtitleCounts {
            videos: i64_to_u32(totals.videos, "videos")?,
            looked: i64_to_u32(totals.looked, "looked")?,
            made: i64_to_u32(totals.made, "made")?,
            languages: self.languages().await?,
        })
    }

    async fn languages(&self) -> Result<Vec<LanguageCount>, StorageError> {
        let every = serde_json::to_string(&SubtitleLanguage::ALL)?;
        // `query!` looks up what table a plain column is of, and fails on `json_each`'s.
        sqlx::query!(
            r#"SELECT CAST(language.value AS TEXT) AS "language!: String",
                      count(w.id) AS "lacking!: i64",
                      COALESCE(sum(w.english_beside = 1 OR w.english IN ('track', 'captions')), 0)
                          AS "from_text!: i64",
                      COALESCE(sum(w.english_beside = 0 AND w.english = 'sound'), 0)
                          AS "from_sound!: i64"
                 FROM json_each(?1) AS language
                 LEFT JOIN subtitle_work w
                   ON w.seen IS NOT NULL
                  AND language.value NOT IN (SELECT value FROM json_each(w.in_file)
                                             UNION ALL SELECT value FROM json_each(w.beside)
                                             UNION ALL SELECT value FROM json_each(w.own))
                GROUP BY language.key
                ORDER BY language.key"#,
            every,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            Ok(LanguageCount {
                language: str_to_subtitle_language(&row.language, "language")?,
                lacking: i64_to_u32(row.lacking, "lacking")?,
                from_text: i64_to_u32(row.from_text, "from_text")?,
                from_sound: i64_to_u32(row.from_sound, "from_sound")?,
            })
        })
        .collect()
    }

    async fn is_there(&self, id: i64) -> Result<bool, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM subtitle_work WHERE id = ?1) AS "there!: bool""#,
            id,
        )
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
    }
}

// The three columns a listing of what lies beside a video fills.
struct BesideColumns {
    others: String,
    english_text: bool,
    own: String,
}

impl BesideColumns {
    fn of(beside: &SubtitlesBeside) -> Result<Self, StorageError> {
        Ok(Self {
            others: codes(beside.others())?,
            english_text: beside.others_english_text(),
            own: codes(beside.own())?,
        })
    }
}

fn codes(languages: &BTreeSet<SubtitleLanguage>) -> Result<String, StorageError> {
    serde_json::to_string(languages).map_err(StorageError::from)
}

fn stamp(stored: &str) -> Result<Stamp, StorageError> {
    stored
        .parse()
        .map_err(|e| StorageError::MalformedData(format!("seen: {e}")))
}

#[cfg(test)]
mod test;
