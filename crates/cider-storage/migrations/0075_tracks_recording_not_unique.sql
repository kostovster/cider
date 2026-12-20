-- Track identity is the album slot, not the recording.
--
-- `tracks.mb_id` is the MusicBrainz *recording* id, and 0033 made it UNIQUE
-- across the library. A recording is not a track: compilations, deluxe
-- editions, live albums and singles share recordings, so the second album to
-- store one lost that track — the refresh loop swallowed the UNIQUE violation,
-- and the Lidarr migration attached the second album's file to the first
-- album's track instead. A `tracks` row is one position on its album's chosen
-- release; its identity is the `(album_id, disc_number, track_number)` slot,
-- which stays UNIQUE. `mb_id` becomes a plain indexed attribute, unique at no
-- scope: one release can carry a recording twice (a mixed and an unmixed disc).
--
-- SQLite cannot drop a column constraint, and DROP COLUMN refuses a UNIQUE
-- column, so `tracks` is rebuilt. It is the first rebuilt table with FK
-- children — `track_files` and `track_history`, both ON DELETE CASCADE — and
-- the textbook rebuild (create, copy, drop, rename; what 0047 did) silently
-- empties both. sqlx-sqlite runs every migration inside one transaction; the
-- `-- no-transaction` marker is honoured by sqlx-postgres only. SQLite ignores
-- `PRAGMA foreign_keys` inside a transaction, so enforcement stays on and
-- `DROP TABLE tracks` cascades into every child row, after which
-- `PRAGMA foreign_key_check` reports nothing because the children are empty.
-- 0047's toggle was a no-op for the same reason; it survived only because its
-- table had no children.
--
-- So the children are rebuilt with the parent: `tracks_new`,
-- `track_files_new` and `track_history_new` (the children REFERENCES
-- tracks_new) are created and filled — every child row is FK-checked on
-- insert — then the old children are dropped, then the old parent, which
-- nothing references any more, so nothing cascades. The renames carry the
-- children's FK clauses over to `tracks`. The DDL is 0033/0034/0035 verbatim
-- except for the dropped UNIQUE and the children's FK target.
--
-- GUARDS. Each guard inserts one boolean into a TEMP table column carrying a
-- CHECK constraint of the guard's name, so a false guard fails this migration:
-- the transaction rolls back, the database is untouched, and ciderd refuses to
-- start (ADR 0003 §4) with the guard's name in the error.
--   tracks_rebuild_schema_shape
--       before the rebuild: the three tables hold exactly the columns, indexes
--       and FK referrers this file recreates, and no trigger. The rebuild would
--       silently drop anything else — a later migration's column, say, because
--       sqlx applies unapplied versions in source order even when a higher
--       version is already applied.
--   tracks_rebuild_fk_clean
--       before and after: no FK violation in the three tables.
--   tracks_rebuild_counts_preserved
--       after: every table holds as many rows as before.
--
-- STAMP. `albums.tracks_refreshed_at` (Unix seconds) marks an album the track
-- refresh loop is done with: the loop refills an album while it is NULL, then
-- stamps it. This migration stamps 0 on every album whose tracks look whole —
-- at least one track, discs numbered from 1 without a missing disc, every
-- disc's tracks numbered 1 to its highest number without a hole (a pregap
-- track 0 aside), and no file in the album's home folder but its own tracks'
-- own files. The rest stay NULL for the loop to repair: gapped and track-less
-- albums, and albums whose folder holds a file the Lidarr leg attached by
-- recording id to another track — a track's second or later file, or the only
-- file of another album's track — which may belong to one of their missing
-- slots. An album's home folder is the `<music root>/<artist>/<album>` folder
-- holding more than half of its tracks' own (lowest-id) files.
--
-- ROLLBACK: the previous binary refuses to start against this database — its
-- migrator does not know version 75. Either restore the pre-deploy DB snapshot
-- alongside the old image, or keep the data with the soft rollback in
-- RUNBOOK.md ("Track identity rebuild (0075)"): delete the version-75
-- `_sqlx_migrations` row, drop `idx_tracks_mb_id` and
-- `albums.tracks_refreshed_at`. The old binary works against the rebuilt,
-- non-unique `tracks`, and a later deploy re-runs this migration cleanly.

CREATE TEMP TABLE tracks_rebuild_guard (
    tracks_rebuild_schema_shape     INTEGER NOT NULL DEFAULT 1
        CONSTRAINT tracks_rebuild_schema_shape CHECK (tracks_rebuild_schema_shape = 1),
    tracks_rebuild_fk_clean         INTEGER NOT NULL DEFAULT 1
        CONSTRAINT tracks_rebuild_fk_clean CHECK (tracks_rebuild_fk_clean = 1),
    tracks_rebuild_counts_preserved INTEGER NOT NULL DEFAULT 1
        CONSTRAINT tracks_rebuild_counts_preserved CHECK (tracks_rebuild_counts_preserved = 1)
) STRICT;

INSERT INTO tracks_rebuild_guard (tracks_rebuild_schema_shape)
SELECT (SELECT count(*) FROM pragma_table_info('tracks')) = 7
   AND (SELECT count(*) FROM pragma_table_info('tracks')
         WHERE name IN ('id', 'album_id', 'mb_id', 'disc_number', 'track_number',
                        'title', 'duration_ms')) = 7
   AND (SELECT count(*) FROM pragma_table_info('track_files')) = 7
   AND (SELECT count(*) FROM pragma_table_info('track_files')
         WHERE name IN ('id', 'track_id', 'path', 'size_bytes', 'quality', 'parsed',
                        'imported_at')) = 7
   AND (SELECT count(*) FROM pragma_table_info('track_history')) = 5
   AND (SELECT count(*) FROM pragma_table_info('track_history')
         WHERE name IN ('id', 'track_id', 'kind', 'release_title', 'created_at')) = 5
   AND (SELECT count(*) FROM sqlite_master
         WHERE type = 'index'
           AND tbl_name IN ('tracks', 'track_files', 'track_history')
           AND name NOT LIKE 'sqlite_autoindex_%') = 3
   AND (SELECT count(*) FROM sqlite_master
         WHERE type = 'index'
           AND ((name = 'idx_tracks_album_id' AND tbl_name = 'tracks')
             OR (name = 'idx_track_files_track_id' AND tbl_name = 'track_files')
             OR (name = 'idx_track_history_track_created' AND tbl_name = 'track_history'))) = 3
   AND (SELECT count(*) FROM sqlite_master
         WHERE type = 'index' AND tbl_name = 'tracks'
           AND name LIKE 'sqlite_autoindex_%') IN (1, 2)
   AND (SELECT count(*) FROM sqlite_master
         WHERE type = 'index' AND tbl_name = 'track_files'
           AND name LIKE 'sqlite_autoindex_%') = 1
   AND (SELECT count(*) FROM sqlite_master
         WHERE type = 'index' AND tbl_name = 'track_history'
           AND name LIKE 'sqlite_autoindex_%') = 0
   AND NOT EXISTS (SELECT 1 FROM sqlite_master
                    WHERE type = 'trigger'
                      AND tbl_name IN ('tracks', 'track_files', 'track_history'))
   AND (SELECT count(*) FROM sqlite_master m, pragma_foreign_key_list(m.name) f
         WHERE m.type = 'table'
           AND lower(f."table") IN ('tracks', 'track_files', 'track_history')) = 2
   AND (SELECT count(*) FROM sqlite_master m, pragma_foreign_key_list(m.name) f
         WHERE m.type = 'table'
           AND ((m.name = 'track_files' AND lower(f."table") = 'tracks')
             OR (m.name = 'track_history' AND lower(f."table") = 'tracks'))) = 2;

INSERT INTO tracks_rebuild_guard (tracks_rebuild_fk_clean)
SELECT NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('tracks'))
   AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('track_files'))
   AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('track_history'));

CREATE TEMP TABLE tracks_rebuild_pre AS
SELECT (SELECT count(*) FROM tracks)        AS track_rows,
       (SELECT count(*) FROM track_files)   AS file_rows,
       (SELECT count(*) FROM track_history) AS history_rows;

CREATE TABLE tracks_new (
    id           INTEGER PRIMARY KEY,
    album_id     INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    mb_id        TEXT,
    disc_number  INTEGER NOT NULL,
    track_number INTEGER NOT NULL,
    title        TEXT    NOT NULL,
    duration_ms  INTEGER,
    UNIQUE (album_id, disc_number, track_number)
) STRICT;

INSERT INTO tracks_new (id, album_id, mb_id, disc_number, track_number, title, duration_ms)
SELECT id, album_id, mb_id, disc_number, track_number, title, duration_ms FROM tracks;

CREATE TABLE track_files_new (
    id          INTEGER PRIMARY KEY,
    track_id    INTEGER NOT NULL REFERENCES tracks_new(id) ON DELETE CASCADE,
    path        TEXT    NOT NULL UNIQUE,
    size_bytes  INTEGER NOT NULL,
    quality     TEXT,
    parsed      TEXT,
    imported_at INTEGER NOT NULL
) STRICT;

INSERT INTO track_files_new (id, track_id, path, size_bytes, quality, parsed, imported_at)
SELECT id, track_id, path, size_bytes, quality, parsed, imported_at FROM track_files;

CREATE TABLE track_history_new (
    id            INTEGER PRIMARY KEY,
    track_id      INTEGER NOT NULL REFERENCES tracks_new(id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL,
    release_title TEXT,
    created_at    INTEGER NOT NULL
) STRICT;

INSERT INTO track_history_new (id, track_id, kind, release_title, created_at)
SELECT id, track_id, kind, release_title, created_at FROM track_history;

DROP TABLE track_history;
DROP TABLE track_files;
DROP TABLE tracks;

ALTER TABLE tracks_new        RENAME TO tracks;
ALTER TABLE track_files_new   RENAME TO track_files;
ALTER TABLE track_history_new RENAME TO track_history;

CREATE INDEX idx_tracks_album_id ON tracks (album_id);
CREATE INDEX idx_tracks_mb_id ON tracks (mb_id);
CREATE INDEX idx_track_files_track_id ON track_files (track_id);
CREATE INDEX idx_track_history_track_created ON track_history (track_id, created_at);

INSERT INTO tracks_rebuild_guard (tracks_rebuild_counts_preserved)
SELECT (SELECT count(*) FROM tracks) = track_rows
   AND (SELECT count(*) FROM track_files) = file_rows
   AND (SELECT count(*) FROM track_history) = history_rows
  FROM tracks_rebuild_pre;

INSERT INTO tracks_rebuild_guard (tracks_rebuild_fk_clean)
SELECT NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('tracks'))
   AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('track_files'))
   AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('track_history'));

ALTER TABLE albums ADD COLUMN tracks_refreshed_at INTEGER;

-- Every track file with its album folder: the longest music root it sits under
-- plus the next two path components (`<root>/<artist>/<album>`), NULL when the
-- file is outside every music root or not two folders below one. `is_own`
-- marks a track's lowest-id file; every other file of the track is surplus.
CREATE TEMP TABLE tracks_rebuild_file_folder AS
WITH rooted AS (
    SELECT f.id AS file_id, f.track_id, t.album_id, f.path,
           (SELECT rtrim(r.path, '/') FROM root_folders r
             WHERE r.media_type = 'music'
               AND substr(f.path, 1, length(rtrim(r.path, '/')) + 1) = rtrim(r.path, '/') || '/'
             ORDER BY length(rtrim(r.path, '/')) DESC
             LIMIT 1) AS root
      FROM track_files f
      JOIN tracks t ON t.id = f.track_id
),
split AS (
    SELECT file_id, track_id, album_id, path, root,
           instr(substr(path, length(root) + 2), '/') AS artist_end,
           instr(substr(substr(path, length(root) + 2),
                        instr(substr(path, length(root) + 2), '/') + 1), '/') AS album_end
      FROM rooted
)
SELECT file_id, track_id, album_id,
       file_id = (SELECT min(o.id) FROM track_files o WHERE o.track_id = split.track_id) AS is_own,
       CASE WHEN root IS NOT NULL AND 0 < artist_end AND 0 < album_end
            THEN substr(path, 1, length(root) + artist_end + album_end)
       END AS folder
  FROM split;

-- The home folder of every album that has one: the folder holding more than
-- half of the album's own files.
CREATE TEMP TABLE tracks_rebuild_home AS
SELECT own.album_id, own.folder
  FROM tracks_rebuild_file_folder own
 WHERE own.is_own AND own.folder IS NOT NULL
 GROUP BY own.album_id, own.folder
HAVING count(*) * 2 > (SELECT count(*) FROM tracks_rebuild_file_folder every_own
                        WHERE every_own.album_id = own.album_id AND every_own.is_own);

UPDATE albums SET tracks_refreshed_at = 0
 WHERE EXISTS (SELECT 1 FROM tracks t WHERE t.album_id = albums.id)
   AND (SELECT min(disc_number) = 1 AND max(disc_number) = count(DISTINCT disc_number)
          FROM tracks t WHERE t.album_id = albums.id)
   AND NOT EXISTS (SELECT 1
                     FROM (SELECT sum(track_number >= 1) AS numbered,
                                  max(track_number) AS highest
                             FROM tracks t WHERE t.album_id = albums.id
                            GROUP BY disc_number)
                    WHERE numbered < highest)
   AND NOT EXISTS (SELECT 1
                     FROM tracks_rebuild_home home
                     JOIN tracks_rebuild_file_folder stray
                       ON stray.folder = home.folder
                      AND (NOT stray.is_own OR stray.album_id <> home.album_id)
                    WHERE home.album_id = albums.id);

DROP TABLE tracks_rebuild_home;
DROP TABLE tracks_rebuild_file_folder;
DROP TABLE tracks_rebuild_pre;
DROP TABLE tracks_rebuild_guard;
