//! Dynamic `WHERE` assembly for list endpoints whose filter set is decided at
//! runtime.
//!
//! sqlx's compile-time `query_as!` macro cannot express an optional filter —
//! the SQL text is fixed at compile time.

use std::ops::Range;

use jiff::Timestamp;
use sqlx::QueryBuilder;
use sqlx::Sqlite;

use crate::error::StorageError;

const LIKE_ESCAPE: char = '\\';

const RELEASE_COLUMNS: [&str; 3] = ["in_cinemas_at", "digital_release_at", "physical_release_at"];

/// The optional filter set for a movie list query. Every field `None` lists
/// the whole library; any `Some` narrows it. All filters combine with `AND`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovieFilter {
    /// Restrict to the movies with these ids, or `None` for any.
    pub ids: Option<Vec<i64>>,
    /// Restrict to monitored / unmonitored movies, or `None` for either.
    pub monitored: Option<bool>,
    /// Restrict to a single root folder, or `None` for any.
    pub root_folder_id: Option<i64>,
    /// Restrict to a single quality profile, or `None` for any.
    pub quality_profile_id: Option<i64>,
    /// Lower bound on release year (inclusive), or `None` for no lower bound.
    pub year_min: Option<i64>,
    /// Upper bound on release year (inclusive), or `None` for no upper bound.
    pub year_max: Option<i64>,
    /// Substring the title must contain, or `None` to match any title. Matched
    /// as a `LIKE '%term%'` with `%`/`_`/`\` in `term` escaped, so the term is
    /// treated literally; SQLite's `LIKE` folds ASCII letters only, so ASCII
    /// case is ignored and any other character must match exactly.
    pub title_contains: Option<String>,
    /// Restrict to movies with a cinema, digital or physical release inside the
    /// half-open window, or `None` for any.
    pub released_within: Option<Range<Timestamp>>,
}

impl MovieFilter {
    /// Whether any filter is set. When `false`, [`Self::push_where`] appends
    /// nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_none()
            && self.monitored.is_none()
            && self.root_folder_id.is_none()
            && self.quality_profile_id.is_none()
            && self.year_min.is_none()
            && self.year_max.is_none()
            && self.title_contains.is_none()
            && self.released_within.is_none()
    }

    /// Append a parameterised ` WHERE <conds>` clause to `builder` for every
    /// set filter, joined by ` AND `. A no-op when [`Self::is_empty`].
    ///
    /// Each value is `push_bind`-ed, never string-interpolated; the title
    /// term is wrapped in `%…%` with `LIKE` metacharacters escaped.
    ///
    /// # Errors
    /// [`StorageError::Json`] if [`Self::ids`] cannot be encoded.
    pub fn push_where(&self, builder: &mut QueryBuilder<Sqlite>) -> Result<(), StorageError> {
        if self.is_empty() {
            return Ok(());
        }
        let mut separated = SeparatedWhere::new(builder);
        if let Some(ids) = &self.ids {
            separated.one_of("movies.id", ids)?;
        }
        if let Some(monitored) = self.monitored {
            separated.condition("monitored = ", monitored);
        }
        if let Some(root_folder_id) = self.root_folder_id {
            separated.condition("root_folder_id = ", root_folder_id);
        }
        if let Some(quality_profile_id) = self.quality_profile_id {
            separated.condition("quality_profile_id = ", quality_profile_id);
        }
        if let Some(year_min) = self.year_min {
            separated.condition("year >= ", year_min);
        }
        if let Some(year_max) = self.year_max {
            separated.condition("year <= ", year_max);
        }
        if let Some(term) = &self.title_contains {
            let pattern = format!("%{}%", escape_like(term));
            separated.title_like(pattern);
        }
        if let Some(window) = &self.released_within {
            separated.any_within(&RELEASE_COLUMNS, window);
        }
        Ok(())
    }
}

/// The optional filter set for a series list query. Every field `None` lists
/// the whole library; any `Some` narrows it. All filters combine with `AND`.
///
/// `status` is matched against the lowercase string discriminant the
/// `series.status` column stores (mapped by `status_to_str`/`str_to_status` in
/// `repo::series`); the repo supplies that string, so this type stays free of a
/// `cider-core` dependency and the value is still `push_bind`-ed rather than
/// interpolated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesFilter {
    /// Restrict to the series with these ids, or `None` for any.
    pub ids: Option<Vec<i64>>,
    /// Restrict to monitored / unmonitored series, or `None` for either.
    pub monitored: Option<bool>,
    /// Restrict to a single root folder, or `None` for any.
    pub root_folder_id: Option<i64>,
    /// Restrict to a single quality profile, or `None` for any.
    pub quality_profile_id: Option<i64>,
    /// Restrict to a single broadcast status (the lowercase string discriminant
    /// mapped by `status_to_str`/`str_to_status`, e.g. `"continuing"`), or
    /// `None` for any.
    pub status: Option<String>,
    /// Substring the title must contain, or `None` to match any title. Matched as a `LIKE '%term%'` with
    /// `%`/`_`/`\` in `term` escaped, so the term is treated literally; SQLite's
    /// `LIKE` folds ASCII letters only, so ASCII case is ignored and any other
    /// character must match exactly.
    pub title_contains: Option<String>,
}

impl SeriesFilter {
    /// Whether any filter is set. When `false`, [`Self::push_where`] appends
    /// nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_none()
            && self.monitored.is_none()
            && self.root_folder_id.is_none()
            && self.quality_profile_id.is_none()
            && self.status.is_none()
            && self.title_contains.is_none()
    }

    /// Append a parameterised ` WHERE <conds>` clause to `builder` for every
    /// set filter, joined by ` AND `. A no-op when [`Self::is_empty`].
    ///
    /// Each value is `push_bind`-ed, never string-interpolated (the
    /// *Parameterized SQL only* convention).
    ///
    /// # Errors
    /// [`StorageError::Json`] if [`Self::ids`] cannot be encoded.
    pub fn push_where(&self, builder: &mut QueryBuilder<Sqlite>) -> Result<(), StorageError> {
        if self.is_empty() {
            return Ok(());
        }
        let mut separated = SeparatedWhere::new(builder);
        if let Some(ids) = &self.ids {
            separated.one_of("series.id", ids)?;
        }
        if let Some(monitored) = self.monitored {
            // Top-level monitored is derived, from the seasons, the episodes and
            // the New seasons switch. `(... OR ...) = ?` binds
            // the requested bool as SQLite's `0`/`1`, so both the `true` and
            // `false` filters work off the same correlated subqueries.
            separated.condition(
                crate::repo::with_sql!(concat { SERIES_MONITORED, " = " }),
                monitored,
            );
        }
        if let Some(root_folder_id) = self.root_folder_id {
            separated.condition("series.root_folder_id = ", root_folder_id);
        }
        if let Some(quality_profile_id) = self.quality_profile_id {
            separated.condition("series.quality_profile_id = ", quality_profile_id);
        }
        if let Some(status) = &self.status {
            separated.condition("series.status = ", status.clone());
        }
        if let Some(term) = &self.title_contains {
            let pattern = format!("%{}%", escape_like(term));
            separated.title_like_col("series.title", pattern);
        }
        Ok(())
    }
}

struct SeparatedWhere<'b> {
    builder: &'b mut QueryBuilder<Sqlite>,
    started: bool,
}

impl<'b> SeparatedWhere<'b> {
    fn new(builder: &'b mut QueryBuilder<Sqlite>) -> Self {
        Self {
            builder,
            started: false,
        }
    }

    fn condition<'t, T>(&mut self, fragment: &str, value: T)
    where
        T: sqlx::Encode<'t, Sqlite> + sqlx::Type<Sqlite>,
    {
        self.keyword();
        self.builder.push(fragment).push_bind(value);
    }

    fn one_of(&mut self, column: &str, ids: &[i64]) -> Result<(), StorageError> {
        let ids = serde_json::to_string(ids)?;
        self.keyword();
        self.builder
            .push(column)
            .push(" IN (SELECT value FROM json_each(")
            .push_bind(ids)
            .push("))");
        Ok(())
    }

    fn title_like(&mut self, pattern: String) {
        self.title_like_col("title", pattern);
    }

    // The column name is a compile-time string literal (never operator input), so it is the one piece appended raw; the term is always `push_bind`-ed.
    fn title_like_col(&mut self, column: &str, pattern: String) {
        self.keyword();
        self.builder
            .push(column)
            .push(" LIKE ")
            .push_bind(pattern)
            .push(" ESCAPE ")
            .push_bind(LIKE_ESCAPE.to_string());
    }

    // The column names are compile-time literals; only the bounds are values.
    fn any_within(&mut self, columns: &[&str], window: &Range<Timestamp>) {
        self.keyword();
        self.builder.push("(");
        let mut terms = self.builder.separated(" OR ");
        for column in columns {
            terms
                .push(format_args!("({column} >= "))
                .push_bind_unseparated(window.start.as_second())
                .push_unseparated(format_args!(" AND {column} < "))
                .push_bind_unseparated(window.end.as_second())
                .push_unseparated(")");
        }
        self.builder.push(")");
    }

    fn keyword(&mut self) {
        self.builder
            .push(if self.started { " AND " } else { " WHERE " });
        self.started = true;
    }
}

fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        if ch == '%' || ch == '_' || ch == LIKE_ESCAPE {
            out.push(LIKE_ESCAPE);
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod test {
    use super::{MovieFilter, escape_like};

    #[test]
    fn empty_filter_is_empty() {
        assert!(MovieFilter::default().is_empty());
    }

    #[test]
    fn any_set_field_is_not_empty() {
        assert!(
            !MovieFilter {
                monitored: Some(true),
                ..MovieFilter::default()
            }
            .is_empty()
        );
        assert!(
            !MovieFilter {
                title_contains: Some("matrix".to_owned()),
                ..MovieFilter::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn escape_like_escapes_wildcards_and_escape_char() {
        assert_eq!("100\\% \\_clean\\\\", escape_like("100% _clean\\"));
    }

    #[test]
    fn escape_like_leaves_plain_text_untouched() {
        assert_eq!("The Matrix", escape_like("The Matrix"));
    }

    #[test]
    fn series_empty_filter_is_empty() {
        use super::SeriesFilter;
        assert!(SeriesFilter::default().is_empty());
    }

    #[test]
    fn series_any_set_field_is_not_empty() {
        use super::SeriesFilter;
        assert!(
            !SeriesFilter {
                monitored: Some(true),
                ..SeriesFilter::default()
            }
            .is_empty()
        );
        assert!(
            !SeriesFilter {
                status: Some("continuing".to_owned()),
                ..SeriesFilter::default()
            }
            .is_empty()
        );
        assert!(
            !SeriesFilter {
                title_contains: Some("breaking".to_owned()),
                ..SeriesFilter::default()
            }
            .is_empty()
        );
    }
}
