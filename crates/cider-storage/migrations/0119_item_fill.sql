-- A grab can cover single tracks of its album, an album counts its empty
-- automatic searches, each track records when the search last searched it, and
-- a refusal can name the track it was for.
--
-- `grab_tracks` holds each track an item grab covers and the file the grab
-- selected for it, relative to the download. A grab with a row here is an item
-- grab; its `album_id` names the album the track is on. A deleted track leaves
-- its row with no track, so the grab stays an item grab. It starts empty.
--
-- `albums.empty_search_cycles` counts the automatic album searches that found
-- nothing, and the album grabs the music import loop retired as bringing
-- nothing new; an album grab whose import gives a track its file sets it back
-- to 0. Every album starts at 0.
--
-- `tracks.last_search_at` is when a search last searched the track on its own.
-- Each track starts at its album's stamp, the last time a search could have
-- looked for it, so the upgrade searches nothing early.
--
-- `grab_refusal.track_id` names the track a refused item copy was grabbed for;
-- every refusal kept starts with none.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 119 from `_sqlx_migrations`, fail every open item grab, drop the
-- table and the three columns in one transaction (RUNBOOK.md "Soft rollback to
-- v0.50.0 (0100 to 0119)"); every grab, album, track and refusal is kept.

CREATE TABLE grab_tracks (
    id       INTEGER PRIMARY KEY,
    grab_id  INTEGER NOT NULL REFERENCES grab_history(id) ON DELETE CASCADE,
    track_id INTEGER REFERENCES tracks(id) ON DELETE SET NULL,
    file     TEXT    NOT NULL,
    UNIQUE (grab_id, track_id)
) STRICT;

CREATE INDEX idx_grab_tracks_track ON grab_tracks (track_id);

ALTER TABLE albums ADD COLUMN empty_search_cycles INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tracks ADD COLUMN last_search_at INTEGER;
ALTER TABLE grab_refusal ADD COLUMN track_id INTEGER REFERENCES tracks(id) ON DELETE CASCADE;

UPDATE tracks
   SET last_search_at = (SELECT albums.last_search_at FROM albums
                          WHERE albums.id = tracks.album_id);
