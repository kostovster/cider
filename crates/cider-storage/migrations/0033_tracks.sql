-- Tracks — the tracks of an album cider tracks (Phase 6).
--
-- `mb_id` is the optional MusicBrainz recording identifier (UNIQUE when
-- present). `disc_number` / `track_number` place the track within its album;
-- the pair is UNIQUE with `album_id` so an album never holds two tracks at the
-- same disc/track slot. `duration_ms` is the track length in milliseconds,
-- NULL when unknown.
--
-- `album_id` → albums ON DELETE CASCADE: deleting an album (or its artist)
-- removes its tracks. The `album_id` index backs the per-album track list; the
-- `(album_id, disc_number, track_number)` UNIQUE index doubles as the
-- duplicate-slot guard and the per-album ordered read.

CREATE TABLE IF NOT EXISTS tracks (
    id           INTEGER PRIMARY KEY,
    album_id     INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    mb_id        TEXT    UNIQUE,
    disc_number  INTEGER NOT NULL,
    track_number INTEGER NOT NULL,
    title        TEXT    NOT NULL,
    duration_ms  INTEGER,
    UNIQUE (album_id, disc_number, track_number)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_tracks_album_id ON tracks (album_id);
