-- Artists — the music library records cider tracks (Phase 6 / Lidarr
-- replacement).
--
-- `mb_id` is the optional MusicBrainz identifier (`MbId::as_str()` canonical
-- lowercase UUID) and is UNIQUE when present: an artist appears at most once.
-- `sort_name` is the name used for ordering. `monitored` is an INTEGER bool.
-- `path` is the artist's library folder, NULL until laid down. The `*_at`
-- columns are i64 Unix-second timestamps; `added_at` is required,
-- `last_search_at` is NULL until the search loop first runs.
--
-- Foreign keys: `metadata_profile_id` → metadata_profiles,
-- `quality_profile_id` → quality_profiles, `root_folder_id` → root_folders.
-- All three RESTRICT on delete (the default) — a profile or root folder in use
-- by an artist cannot be dropped out from under it; the repo surfaces the FK
-- error rather than orphaning artists. (albums / tracks / files / history
-- cascade FROM artists in their own migrations.)
--
-- Indexes back the hot lookups: `mb_id` UNIQUE (add-by-mbid dedupe + point
-- lookup), `monitored` (the search loop's candidate scan), and
-- `last_search_at` (least-recently-searched ordering).

CREATE TABLE IF NOT EXISTS artists (
    id                  INTEGER PRIMARY KEY,
    mb_id               TEXT    UNIQUE,
    name                TEXT    NOT NULL,
    sort_name           TEXT    NOT NULL,
    monitored           INTEGER NOT NULL,
    metadata_profile_id INTEGER NOT NULL REFERENCES metadata_profiles(id),
    quality_profile_id  INTEGER NOT NULL REFERENCES quality_profiles(id),
    root_folder_id      INTEGER NOT NULL REFERENCES root_folders(id),
    path                TEXT,
    added_at            INTEGER NOT NULL,
    last_search_at      INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_artists_monitored ON artists (monitored);
CREATE INDEX IF NOT EXISTS idx_artists_last_search_at ON artists (last_search_at);
