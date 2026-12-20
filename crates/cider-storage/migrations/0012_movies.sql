-- Movies — the library records cider tracks (Phase 4 / Radarr replacement).
--
-- `tmdb_id` is the natural key and UNIQUE: a movie appears at most once.
-- `imdb_id` is the optional `ImdbId::as_str()` canonical form. `genres` is a
-- JSON array of strings. `availability_min` is the
-- `AvailabilityRequirement::as_str()` storage-contract string. Poster /
-- backdrop URLs are the `Url` string form, NULL when absent. The four
-- `*_at` columns are i64 Unix-second timestamps, NULL when the date is
-- unknown; `added_at` is required.
--
-- Foreign keys: `root_folder_id` → root_folders, `quality_profile_id` →
-- quality_profiles. Both RESTRICT on delete (the default) — a root folder or
-- quality profile in use by a movie cannot be dropped out from under it; the
-- repo surfaces the FK error rather than orphaning movies. (movie_files and
-- movie_history cascade FROM movies in their own migrations.)
--
-- Indexes back the hot lookups: `tmdb_id` UNIQUE (add-by-tmdb dedupe + point
-- lookup), `imdb_id` (link-by-imdb), `monitored` (the search loop's
-- candidate scan), and `last_search_at` (least-recently-searched ordering).

CREATE TABLE IF NOT EXISTS movies (
    id                  INTEGER PRIMARY KEY,
    tmdb_id             INTEGER NOT NULL UNIQUE,
    imdb_id             TEXT,
    title               TEXT    NOT NULL,
    original_title      TEXT,
    year                INTEGER,
    runtime_minutes     INTEGER,
    overview            TEXT,
    genres              TEXT    NOT NULL,
    poster_url          TEXT,
    backdrop_url        TEXT,
    monitored           INTEGER NOT NULL,
    root_folder_id      INTEGER NOT NULL REFERENCES root_folders(id),
    quality_profile_id  INTEGER NOT NULL REFERENCES quality_profiles(id),
    availability_min    TEXT    NOT NULL,
    in_cinemas_at       INTEGER,
    digital_release_at  INTEGER,
    physical_release_at INTEGER,
    added_at            INTEGER NOT NULL,
    last_search_at      INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_movies_imdb_id ON movies (imdb_id);
CREATE INDEX IF NOT EXISTS idx_movies_monitored ON movies (monitored);
CREATE INDEX IF NOT EXISTS idx_movies_last_search_at ON movies (last_search_at);
