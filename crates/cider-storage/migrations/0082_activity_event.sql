-- What cider changed on its own, kept per subject (ADR 0036).
--
-- An import that brings a movie, episode, season or album to its quality
-- cutoff unmonitors it (ADR 0025 §7), and until now only the flag flip and an
-- info log line recorded that. `activity_event` keeps one row per automatic
-- decision, so the UI can say why an item stopped being watched and when.
-- The per-leaf history tables stay the record of grabs, imports, upgrades,
-- failures and deletes; nothing is written to both.
--
-- `subject_kind` + `subject_id` name the subject. There is no foreign key: a
-- subject is one of four tables. `kind` is what happened, `reason` the Rust
-- enum code for why (`cutoff_reached` for an import's unmonitor, `flag_set`
-- for a remonitor), and `detail` an optional bounded JSON object. Events are
-- ordered by `id`, the order they were written; `at` (Unix seconds) is when.
--
-- Triggers own two rules, so no write path can miss them:
--
-- - `monitored` going 0 -> 1 on movies, seasons, episodes or albums appends a
--   `remonitored` event, whatever wrote it (a single PATCH, a series or artist
--   fan-out, the MCP toggle, a later code path). An auto-unmonitor note shows
--   only while the newest of a subject's auto_unmonitored / remonitored events
--   is the auto_unmonitored one.
-- - Deleting a movie, season, episode or album deletes its events, also when
--   the row goes through an ON DELETE CASCADE (a series or artist delete), so
--   a later row that takes the freed id inherits none of them (#750).
--
-- A migration that rebuilds one of the four tables must recreate its two
-- triggers: DROP TABLE drops them. The migration tests pin the trigger set.
--
-- Nothing is backfilled: an item an earlier release unmonitored at its cutoff
-- has no event and shows no note.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 82 from `_sqlx_migrations`, drop the eight triggers and drop the
-- table (its indexes go with it), in one transaction; the triggers must go
-- first or a later monitor flip fails on the missing table. The previous
-- release then reads exactly the schema it shipped. RUNBOOK.md "Soft rollback
-- to v0.39.0 (0082)".

CREATE TABLE activity_event (
    id           INTEGER PRIMARY KEY,
    at           INTEGER NOT NULL,
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('movie', 'episode', 'season', 'album')),
    subject_id   INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('auto_unmonitored', 'remonitored', 'search_outcome')),
    reason       TEXT NOT NULL,
    detail       TEXT CHECK (detail IS NULL OR (json_valid(detail) AND length(detail) <= 2048))
) STRICT;

CREATE INDEX idx_activity_event_subject ON activity_event (subject_kind, subject_id, at);
CREATE INDEX idx_activity_event_at ON activity_event (at);

CREATE TRIGGER activity_event_movie_remonitored
AFTER UPDATE OF monitored ON movies
WHEN OLD.monitored = 0 AND NEW.monitored = 1
BEGIN
    INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason)
    VALUES (unixepoch(), 'movie', NEW.id, 'remonitored', 'flag_set');
END;

CREATE TRIGGER activity_event_season_remonitored
AFTER UPDATE OF monitored ON seasons
WHEN OLD.monitored = 0 AND NEW.monitored = 1
BEGIN
    INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason)
    VALUES (unixepoch(), 'season', NEW.id, 'remonitored', 'flag_set');
END;

CREATE TRIGGER activity_event_episode_remonitored
AFTER UPDATE OF monitored ON episodes
WHEN OLD.monitored = 0 AND NEW.monitored = 1
BEGIN
    INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason)
    VALUES (unixepoch(), 'episode', NEW.id, 'remonitored', 'flag_set');
END;

CREATE TRIGGER activity_event_album_remonitored
AFTER UPDATE OF monitored ON albums
WHEN OLD.monitored = 0 AND NEW.monitored = 1
BEGIN
    INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason)
    VALUES (unixepoch(), 'album', NEW.id, 'remonitored', 'flag_set');
END;

CREATE TRIGGER activity_event_movie_deleted
AFTER DELETE ON movies
BEGIN
    DELETE FROM activity_event WHERE subject_kind = 'movie' AND subject_id = OLD.id;
END;

CREATE TRIGGER activity_event_season_deleted
AFTER DELETE ON seasons
BEGIN
    DELETE FROM activity_event WHERE subject_kind = 'season' AND subject_id = OLD.id;
END;

CREATE TRIGGER activity_event_episode_deleted
AFTER DELETE ON episodes
BEGIN
    DELETE FROM activity_event WHERE subject_kind = 'episode' AND subject_id = OLD.id;
END;

CREATE TRIGGER activity_event_album_deleted
AFTER DELETE ON albums
BEGIN
    DELETE FROM activity_event WHERE subject_kind = 'album' AND subject_id = OLD.id;
END;
