-- Movie history — the per-movie audit trail (Phase 4).
--
-- One row per library event. `event` is the `MovieHistoryKind::as_str()`
-- storage-contract string (`grabbed`/`imported`/`upgraded`/`failed`/
-- `deleted`); the repo parses it back, surfacing a typed error on an
-- unrecognised string rather than panicking. `detail` is optional free-form
-- human text (release name, error message). `created_at` is an i64
-- Unix-second timestamp.
--
-- `movie_id` → movies ON DELETE CASCADE: a movie's history is removed with
-- the movie. The (movie_id, created_at) index backs the "recent history for
-- this movie, newest first" read without a full-table scan.

CREATE TABLE IF NOT EXISTS movie_history (
    id         INTEGER PRIMARY KEY,
    movie_id   INTEGER NOT NULL REFERENCES movies(id) ON DELETE CASCADE,
    event      TEXT    NOT NULL,
    detail     TEXT,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_movie_history_movie_created
    ON movie_history (movie_id, created_at);
