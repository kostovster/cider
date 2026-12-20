-- Series — the TV library records cider tracks (Phase 5 / Sonarr replacement).
--
-- `tvdb_id` is the natural key and UNIQUE: a series appears at most once.
-- `tmdb_id` is the optional cross-reference, also UNIQUE when present.
-- `imdb_id` is the optional `ImdbId::as_str()` canonical form. `status` is a
-- lowercase string discriminant (`continuing`/`ended`/`upcoming`) mapped by
-- `status_to_str`/`str_to_status` in `repo::series`; `monitored` is an INTEGER
-- bool. `path` is the series'
-- library folder, NULL until laid down. The `*_at` columns are i64
-- Unix-second timestamps; `added_at` is required, `last_search_at` is NULL
-- until the search loop first runs.
--
-- Foreign keys: `root_folder_id` → root_folders, `quality_profile_id` →
-- quality_profiles. Both RESTRICT on delete (the default) — a root folder or
-- quality profile in use by a series cannot be dropped out from under it; the
-- repo surfaces the FK error rather than orphaning series. (seasons / episodes
-- cascade FROM series in their own migrations.)
--
-- Indexes back the hot lookups: `tvdb_id` / `tmdb_id` UNIQUE (add-by-id dedupe
-- + point lookup), `monitored` (the search loop's candidate scan), and
-- `last_search_at` (least-recently-searched ordering).

CREATE TABLE IF NOT EXISTS series (
    id                 INTEGER PRIMARY KEY,
    tvdb_id            INTEGER NOT NULL UNIQUE,
    tmdb_id            INTEGER UNIQUE,
    imdb_id            TEXT,
    title              TEXT    NOT NULL,
    original_title     TEXT,
    year               INTEGER,
    status             TEXT    NOT NULL,
    overview           TEXT,
    monitored          INTEGER NOT NULL,
    quality_profile_id INTEGER NOT NULL REFERENCES quality_profiles(id),
    root_folder_id     INTEGER NOT NULL REFERENCES root_folders(id),
    path               TEXT,
    added_at           INTEGER NOT NULL,
    last_search_at     INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_series_monitored ON series (monitored);
CREATE INDEX IF NOT EXISTS idx_series_last_search_at ON series (last_search_at);
