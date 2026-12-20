-- Track files — the imported files backing a track (Phase 6).
--
-- One row per imported file. `path` is the absolute path on disk and is
-- UNIQUE across the library: a single file backs at most one track_file row,
-- so a re-import that lands the same path is a conflict the import pipeline
-- detects rather than a silent duplicate. `size_bytes` is the file size.
-- `quality` is the resolved quality string (the `QualityTier` serde form),
-- NULL when unclassified. `parsed` is the parsed-release metadata stored as a
-- JSON document (TEXT), NULL when absent. `imported_at` is an i64 Unix-second
-- timestamp.
--
-- `track_id` → tracks ON DELETE CASCADE: deleting a track (or its album /
-- artist) removes its files' rows (the on-disk files are removed by the
-- import/delete pipeline, not by the DB). The `track_id` index backs the
-- per-track file list.

CREATE TABLE IF NOT EXISTS track_files (
    id          INTEGER PRIMARY KEY,
    track_id    INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    path        TEXT    NOT NULL UNIQUE,
    size_bytes  INTEGER NOT NULL,
    quality     TEXT,
    parsed      TEXT,
    imported_at INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_track_files_track_id ON track_files (track_id);
