-- What cider may do with the music files on disk is a switch of its own, and a
-- library scan counts the albums it tidied up.
--
-- `library_settings` is a settings singleton (`CHECK (id = 1)`) seeded with
-- `tidy_music_folders` off: while it is off no scan moves or renames a song but
-- to settle duplicate copies, on every install, those this migration upgrades
-- included. `scan_run.tidied_albums` counts the albums the current or last scan
-- brought into their folder and under their names; the stored run starts at 0.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0138 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- table and the column and delete this version; every other row is kept, and
-- songs already moved stay where they are. The rest of that file goes on down
-- to v0.50.0. CHANGELOG.md names the version that runs it.

CREATE TABLE library_settings (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),
    tidy_music_folders INTEGER NOT NULL DEFAULT 0 CHECK (tidy_music_folders IN (0, 1)),
    updated_at         INTEGER
) STRICT;

INSERT INTO library_settings (id) VALUES (1);

ALTER TABLE scan_run ADD COLUMN tidied_albums INTEGER NOT NULL DEFAULT 0;
