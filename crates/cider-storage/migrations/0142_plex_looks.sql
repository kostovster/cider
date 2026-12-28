-- cider can write an album's genres into Plex and give it a sharper cover.
--
-- `plex_settings.genres_and_covers` is the switch for it, off on every install
-- until it is turned on. `plex_looks` holds what cider last did to an album
-- there, one row for each album it looked for: `entry` is Plex's id of the
-- album's entry (NULL while Plex shows none), `genre_written` and
-- `style_written` what cider last wrote into that field of it (a JSON array of
-- names, NULL when nothing), `cover_put_up` whether its cover is one cider put
-- up, `covers_sought_at` when no sharper cover was found. `seen` is what the
-- album was then, its files, its last move and its genres: once it is something
-- else the album is due again, else at `next_at`, which moves further away with
-- each time in `asked`.
--
-- No row changes, and the table starts empty.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0142 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- table and the column and delete this version; what Plex shows stays as it is.
-- The rest of that file goes on down to v0.50.0. CHANGELOG.md names the version
-- that runs it.

ALTER TABLE plex_settings ADD COLUMN genres_and_covers INTEGER NOT NULL DEFAULT 0
    CHECK (genres_and_covers IN (0, 1));

CREATE TABLE plex_looks (
    album_id         INTEGER PRIMARY KEY REFERENCES albums(id) ON DELETE CASCADE,
    entry            TEXT,
    genre_written    TEXT,
    style_written    TEXT,
    cover_put_up     INTEGER NOT NULL CHECK (cover_put_up IN (0, 1)),
    covers_sought_at INTEGER,
    seen             TEXT    NOT NULL,
    asked            INTEGER NOT NULL,
    next_at          INTEGER NOT NULL
) STRICT;
