-- Movie files — the imported file backing a movie (Phase 4).
--
-- One row per imported file. `path` is the absolute path on disk and is
-- UNIQUE across the library: a single file backs at most one movie_file row,
-- so a re-import that lands the same path is a conflict the import pipeline
-- detects rather than a silent duplicate. `size_bytes` is the file size;
-- `quality` is the JSON `QualityTier` serde form the import resolved to.
-- `added_at` is an i64 Unix-second timestamp.
--
-- `movie_id` → movies ON DELETE CASCADE: deleting a movie removes its files'
-- rows (the on-disk files are removed by the import/delete pipeline, not by
-- the DB).

CREATE TABLE IF NOT EXISTS movie_files (
    id         INTEGER PRIMARY KEY,
    movie_id   INTEGER NOT NULL REFERENCES movies(id) ON DELETE CASCADE,
    path       TEXT    NOT NULL UNIQUE,
    size_bytes INTEGER NOT NULL,
    quality    TEXT    NOT NULL,
    added_at   INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_movie_files_movie_id ON movie_files (movie_id);
