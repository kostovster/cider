//! Domain ↔ row boundary conversions for the movie-library repos.
//!
//! A stored value that does not fit its domain type yields
//! [`StorageError::MalformedData`].

use std::collections::BTreeSet;

use jiff::Timestamp;
use url::Url;

use cider_core::MbId;
use cider_core::TvdbId;
use cider_core::{ImdbId, LanguageCode, QualityTier, SubtitleLanguage, TmdbId};

use crate::error::StorageError;

/// Classify a write error: a UNIQUE-constraint violation becomes
/// [`StorageError::AlreadyExists`] carrying `entity` (so the API can map it to
/// a 409 Conflict); every other failure stays a [`StorageError::Query`].
pub(super) fn write_error(err: sqlx::Error, entity: &str) -> StorageError {
    if is_unique_violation(&err) {
        StorageError::AlreadyExists(entity.to_owned())
    } else {
        StorageError::from(err)
    }
}

pub(super) fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
}

/// Refuse a file landing at `landed` when `replaced` is that very path: the
/// replaced file's row went meanwhile, so its name is not the landing's to take.
///
/// # Errors
/// [`StorageError::AlreadyExists`] naming the path.
pub(super) fn refuse_unrecorded_name(replaced: &str, landed: &str) -> Result<(), StorageError> {
    if replaced == landed {
        Err(StorageError::AlreadyExists(format!(
            "an unrecorded file at {replaced}"
        )))
    } else {
        Ok(())
    }
}

/// Encode a `Timestamp` as the whole Unix seconds stored in a `*_at` column,
/// a fraction truncated toward zero.
pub(super) fn datetime_to_unix(value: Timestamp) -> i64 {
    value.as_second()
}

/// Decode an i64 Unix-second timestamp from a required `*_at` column.
///
/// # Errors
/// [`StorageError::MalformedData`] if the integer is outside the range
/// `Timestamp` can represent.
pub(super) fn unix_to_datetime(value: i64, column: &str) -> Result<Timestamp, StorageError> {
    Timestamp::from_second(value).ok().ok_or_else(|| {
        StorageError::MalformedData(format!("{column}: timestamp {value} out of range"))
    })
}

/// Decode an optional i64 Unix-second timestamp from a nullable `*_at` column.
///
/// # Errors
/// [`StorageError::MalformedData`] if a present integer is out of range.
pub(super) fn unix_to_datetime_opt(
    value: Option<i64>,
    column: &str,
) -> Result<Option<Timestamp>, StorageError> {
    value.map(|v| unix_to_datetime(v, column)).transpose()
}

/// Encode a [`TmdbId`] as the i64 stored in the `tmdb_id` column. The id space
/// is `u32`, which always fits an i64 without loss.
pub(super) fn tmdb_to_i64(id: TmdbId) -> i64 {
    i64::from(id.get())
}

/// Decode the i64 `tmdb_id` column back into a validated [`TmdbId`].
///
/// # Errors
/// [`StorageError::MalformedData`] if the stored integer is not a positive
/// TMDB id (zero, negative, or above the `u32` id space).
pub(super) fn i64_to_tmdb(value: i64) -> Result<TmdbId, StorageError> {
    TmdbId::try_from(value).map_err(|e| StorageError::MalformedData(format!("tmdb_id: {e}")))
}

/// Encode an optional [`TmdbId`] as the nullable i64 stored in a `tmdb_id`
/// column (e.g. a series' cross-reference, which may be absent).
pub(super) fn tmdb_to_i64_opt(id: Option<TmdbId>) -> Option<i64> {
    id.map(tmdb_to_i64)
}

/// Decode an optional i64 `tmdb_id` column back into a validated [`TmdbId`].
///
/// # Errors
/// [`StorageError::MalformedData`] if a present integer is not a positive TMDB
/// id.
pub(super) fn i64_to_tmdb_opt(value: Option<i64>) -> Result<Option<TmdbId>, StorageError> {
    value.map(i64_to_tmdb).transpose()
}

/// Encode a [`TvdbId`] as the i64 stored in the `tvdb_id` column. The id space
/// is `u32`, which always fits an i64 without loss.
pub(super) fn tvdb_to_i64(id: TvdbId) -> i64 {
    i64::from(id.get())
}

/// Decode the i64 `tvdb_id` column back into a validated [`TvdbId`].
///
/// # Errors
/// [`StorageError::MalformedData`] if the stored integer is not a positive
/// TVDB id (zero, negative, or above the `u32` id space).
pub(super) fn i64_to_tvdb(value: i64) -> Result<TvdbId, StorageError> {
    TvdbId::try_from(value).map_err(|e| StorageError::MalformedData(format!("tvdb_id: {e}")))
}

/// Decode the optional `imdb_id` column back into a validated [`ImdbId`].
///
/// # Errors
/// [`StorageError::MalformedData`] if a present string is not canonical
/// `tt\d+`.
pub(super) fn str_to_imdb_opt(value: Option<String>) -> Result<Option<ImdbId>, StorageError> {
    value
        .map(|raw| {
            ImdbId::try_from(raw).map_err(|e| StorageError::MalformedData(format!("imdb_id: {e}")))
        })
        .transpose()
}

/// Decode the optional `original_language` column back into a [`LanguageCode`].
///
/// # Errors
/// [`StorageError::MalformedData`] if a present string is not two ASCII
/// letters.
pub(super) fn str_to_language_opt(
    value: Option<String>,
) -> Result<Option<LanguageCode>, StorageError> {
    value
        .map(|raw| {
            LanguageCode::try_from(raw)
                .map_err(|e| StorageError::MalformedData(format!("original_language: {e}")))
        })
        .transpose()
}

/// Decode an `mb_id` column back into a validated [`MbId`].
///
/// # Errors
/// [`StorageError::MalformedData`] if the string is not a canonical lowercase
/// UUID.
pub(super) fn str_to_mb(value: String) -> Result<MbId, StorageError> {
    MbId::try_from(value).map_err(|e| StorageError::MalformedData(format!("mb_id: {e}")))
}

/// Decode an optional `mb_id` column back into a validated [`MbId`].
///
/// # Errors
/// [`StorageError::MalformedData`] if a present string is not a canonical
/// lowercase UUID.
pub(super) fn str_to_mb_opt(value: Option<String>) -> Result<Option<MbId>, StorageError> {
    value.map(str_to_mb).transpose()
}

pub(super) fn str_to_quality(stored: &str, table: &str) -> Result<QualityTier, StorageError> {
    QualityTier::parse(stored)
        .ok_or_else(|| StorageError::MalformedData(format!("unknown {table} quality {stored:?}")))
}

pub(super) fn str_to_quality_opt(
    value: Option<String>,
    table: &str,
) -> Result<Option<QualityTier>, StorageError> {
    value
        .map(|stored| str_to_quality(&stored, table))
        .transpose()
}

/// Decode the code of a subtitle language.
///
/// # Errors
/// [`StorageError::MalformedData`] if it is no language cider makes subtitles in.
pub(super) fn str_to_subtitle_language(
    stored: &str,
    column: &str,
) -> Result<SubtitleLanguage, StorageError> {
    SubtitleLanguage::from_code(stored).ok_or_else(|| {
        StorageError::MalformedData(format!("{column}: no subtitle language {stored:?}"))
    })
}

/// Decode a JSON array of subtitle-language codes.
///
/// # Errors
/// [`StorageError::MalformedData`] if the text is no such array or names a
/// language cider makes no subtitles in.
pub(super) fn str_to_subtitle_languages(
    stored: &str,
    column: &str,
) -> Result<BTreeSet<SubtitleLanguage>, StorageError> {
    serde_json::from_str(stored)
        .map_err(|e| StorageError::MalformedData(format!("{column}: {stored:?}: {e}")))
}

/// Encode an optional `u16` (year, runtime) as the i64 stored in its column.
pub(super) fn u16_to_i64_opt(value: Option<u16>) -> Option<i64> {
    value.map(i64::from)
}

/// Encode a required `u16` (a season, episode, disc or track number) as the
/// i64 stored in its column.
pub(super) fn u16_to_i64(value: u16) -> i64 {
    i64::from(value)
}

/// Decode a required i64 column back into a `u16` (a season, episode, disc or
/// track number).
///
/// # Errors
/// [`StorageError::MalformedData`] if the integer does not fit a `u16`.
pub(super) fn i64_to_u16(value: i64, column: &str) -> Result<u16, StorageError> {
    u16::try_from(value)
        .map_err(|_overflow| StorageError::MalformedData(format!("{column}: {value} is not a u16")))
}

/// Decode a required i64 aggregate (a `COUNT(*)` / `SUM(...)`) back into a
/// `u32` for an episode- or album-count summary.
///
/// # Errors
/// [`StorageError::MalformedData`] if the integer is negative or exceeds `u32`.
pub(super) fn i64_to_u32(value: i64, column: &str) -> Result<u32, StorageError> {
    u32::try_from(value)
        .map_err(|_overflow| StorageError::MalformedData(format!("{column}: {value} is not a u32")))
}

/// Decode an optional i64 column back into a `u16` (year, runtime).
///
/// # Errors
/// [`StorageError::MalformedData`] if a present integer does not fit a `u16`.
pub(super) fn i64_to_u16_opt(
    value: Option<i64>,
    column: &str,
) -> Result<Option<u16>, StorageError> {
    value
        .map(|v| {
            u16::try_from(v).map_err(|_overflow| {
                StorageError::MalformedData(format!("{column}: {v} is not a u16"))
            })
        })
        .transpose()
}

/// Encode a file size (`u64`) as the i64 stored in the `size_bytes` column.
///
/// # Errors
/// [`StorageError::MalformedData`] if the size exceeds `i64::MAX` (≈ 9.2 EB —
/// unreachable for a real media file, surfaced as a typed error rather than a
/// lossy `as` cast).
pub(super) fn u64_to_i64(value: u64) -> Result<i64, StorageError> {
    i64::try_from(value).map_err(|_overflow| {
        StorageError::MalformedData(format!("size_bytes: {value} exceeds i64::MAX"))
    })
}

/// Decode an i64 `size_bytes` column back into a `u64`.
///
/// # Errors
/// [`StorageError::MalformedData`] if the stored integer is negative.
pub(super) fn i64_to_u64(value: i64) -> Result<u64, StorageError> {
    u64::try_from(value)
        .map_err(|_neg| StorageError::MalformedData(format!("size_bytes: {value} is negative")))
}

/// Encode an optional [`Url`] as the `TEXT` stored in a `*_url` column.
pub(super) fn url_to_string_opt(value: Option<&Url>) -> Option<String> {
    value.map(Url::to_string)
}

/// Decode an optional `*_url` column back into a validated [`Url`].
///
/// # Errors
/// [`StorageError::MalformedData`] if a present string does not parse as a URL.
pub(super) fn str_to_url_opt(
    value: Option<String>,
    column: &str,
) -> Result<Option<Url>, StorageError> {
    value
        .map(|raw| {
            Url::parse(&raw)
                .map_err(|e| StorageError::MalformedData(format!("{column}: {raw:?}: {e}")))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::{datetime_to_unix, unix_to_datetime};
    use crate::error::StorageError;

    fn instant(text: &str) -> Timestamp {
        text.parse().expect("the instant parses")
    }

    #[test]
    fn an_instant_is_stored_as_whole_seconds() {
        assert_eq!(
            [1_700_000_000, 1_700_000_000, 0, -62_135_596_800],
            [
                "2023-11-14T22:13:20Z",
                "2023-11-14T22:13:20.999999999Z",
                "1970-01-01T00:00:00Z",
                "0001-01-01T00:00:00Z",
            ]
            .map(|text| datetime_to_unix(instant(text))),
        );
    }

    #[test]
    fn an_instant_before_1970_with_a_fraction_is_stored_truncated_toward_zero() {
        assert_eq!(-1, datetime_to_unix(instant("1969-12-31T23:59:58.5Z")));
    }

    #[test]
    fn stored_seconds_read_back_as_the_instant_written() {
        assert_eq!(
            [
                instant("2023-11-14T22:13:20Z"),
                instant("1970-01-01T00:00:00Z"),
                instant("0001-01-01T00:00:00Z"),
            ],
            [1_700_000_000, 0, -62_135_596_800]
                .map(|seconds| unix_to_datetime(seconds, "at").expect("in range")),
        );
    }

    #[test]
    fn stored_seconds_out_of_range_are_malformed_data() {
        let err = unix_to_datetime(i64::MAX, "added_at").expect_err("out of range");
        assert!(
            matches!(
                &err,
                StorageError::MalformedData(message)
                    if message == "added_at: timestamp 9223372036854775807 out of range"
            ),
            "got {err:?}",
        );
    }
}
