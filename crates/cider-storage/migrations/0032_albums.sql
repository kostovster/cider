-- Albums — the releases of an artist cider tracks (Phase 6).
--
-- `mb_id` is the optional MusicBrainz release-group identifier and is UNIQUE
-- when present. `release_type` is the `ReleaseType::as_str()` storage-contract
-- string (`Album`/`Ep`/`Single`/…); the repo parses it back, surfacing a typed
-- error on an unrecognised string. `released_at` is an i64 Unix-second
-- timestamp, NULL when the date is unknown. `monitored` is an INTEGER bool.
--
-- `artist_id` → artists ON DELETE CASCADE: deleting an artist removes its
-- albums (and, through their own FKs, the tracks / files / history below). The
-- `artist_id` index backs the per-artist album list.

CREATE TABLE IF NOT EXISTS albums (
    id           INTEGER PRIMARY KEY,
    artist_id    INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE,
    mb_id        TEXT    UNIQUE,
    title        TEXT    NOT NULL,
    release_type TEXT    NOT NULL,
    released_at  INTEGER,
    monitored    INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_albums_artist_id ON albums (artist_id);
