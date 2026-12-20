-- An `activity_event` kind for each file the settle of duplicate copies
-- deletes or moves on disk.
--
-- The library scan, its review pass, a review Adopt and an album rescan keep
-- the best copy of a track and delete the rest; a better copy replaces the
-- recorded file and moves into the album's folder. Each such delete and move
-- is kept as one `copy_settled` event on the album, written in the
-- transaction that records the unit, with the paths it touched in `detail`
-- (`from`, and `to` or `kept`), so a wrong delete can be traced.
--
-- The `kind` CHECK lists the kinds, so the table is rebuilt: the eight 0082
-- triggers on movies, seasons, episodes and albums write into it and are
-- dropped first, then created again exactly as 0082 wrote them. Every event
-- keeps its id, so their order is kept.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0116)" through its 0116 steps,
-- which delete this version and every `copy_settled` row and rebuild the
-- table with the 0082 `kind` CHECK the same way; every other event is kept.

DROP TRIGGER activity_event_movie_remonitored;
DROP TRIGGER activity_event_season_remonitored;
DROP TRIGGER activity_event_episode_remonitored;
DROP TRIGGER activity_event_album_remonitored;
DROP TRIGGER activity_event_movie_deleted;
DROP TRIGGER activity_event_season_deleted;
DROP TRIGGER activity_event_episode_deleted;
DROP TRIGGER activity_event_album_deleted;

CREATE TABLE activity_event_rebuilt (
    id           INTEGER PRIMARY KEY,
    at           INTEGER NOT NULL,
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('movie', 'episode', 'season', 'album')),
    subject_id   INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('auto_unmonitored', 'remonitored', 'search_outcome', 'copy_settled')),
    reason       TEXT NOT NULL,
    detail       TEXT CHECK (detail IS NULL OR (json_valid(detail) AND length(detail) <= 2048))
) STRICT;

INSERT INTO activity_event_rebuilt (id, at, subject_kind, subject_id, kind, reason, detail)
SELECT id, at, subject_kind, subject_id, kind, reason, detail FROM activity_event;

DROP TABLE activity_event;

ALTER TABLE activity_event_rebuilt RENAME TO activity_event;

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
