-- Episode history — the per-episode audit trail (Phase 5).
--
-- One row per library event. `kind` is the `EpisodeHistoryKind::as_str()`
-- storage-contract string (`grabbed`/`imported`/`upgraded`/`failed`/
-- `deleted`); the repo parses it back, surfacing a typed error on an
-- unrecognised string rather than panicking. `release_title`, `quality`, and
-- `error` are optional free-form columns carrying the event's context.
-- `created_at` is an i64 Unix-second timestamp.
--
-- `episode_id` → episodes ON DELETE CASCADE: an episode's history is removed
-- with the episode (itself cascaded from its season / series). The
-- (episode_id, created_at) index backs the "recent history for this episode,
-- newest first" read without a full-table scan.

CREATE TABLE IF NOT EXISTS episode_history (
    id            INTEGER PRIMARY KEY,
    episode_id    INTEGER NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL,
    release_title TEXT,
    quality       TEXT,
    error         TEXT,
    created_at    INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_episode_history_episode_created
    ON episode_history (episode_id, created_at);
