-- Episode files — the imported files backing episodes (Phase 5).
--
-- One row per imported file. `path` is the absolute path on disk and is
-- UNIQUE across the library: a single file backs at most one episode_file row,
-- so a re-import that lands the same path is a conflict the import pipeline
-- detects rather than a silent duplicate. `size_bytes` is the file size.
-- `quality` is the resolved quality string, NULL when unclassified. `parsed`
-- is the parsed-release metadata stored as a JSON document (TEXT), NULL when
-- absent. `imported_at` is an i64 Unix-second timestamp.
--
-- There is deliberately NO foreign key from this table to `episodes`: a single
-- file can back MORE than one episode (a multi-episode release file), so the
-- file↔episode link is the many-to-many `episode_file_episodes` join table,
-- which owns the relationship and cascades the link rows.

CREATE TABLE IF NOT EXISTS episode_files (
    id          INTEGER PRIMARY KEY,
    path        TEXT    NOT NULL UNIQUE,
    size_bytes  INTEGER NOT NULL,
    quality     TEXT,
    parsed      TEXT,
    imported_at INTEGER NOT NULL
) STRICT;
