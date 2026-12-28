-- Whether cider writes its names into the songs is a switch of its own; each
-- song's record can say which names the song was last looked at with, and a
-- library scan counts the songs it wrote names into.
--
-- `library_settings.tag_music_files` is off on every install, those this
-- migration upgrades included: while it is off cider writes names only into a
-- file it moves into its title's folder or puts in the place of another there: a
-- song fetched for one missing track, a better copy, the kept one of duplicate
-- copies, a merged album's song or one the start-up check moves to another
-- track. `track_files.names_mark` is a mark of the names (album, artist,
-- numbers, year and ids) the file was last looked at with, so one whose
-- names did not change since is not opened again; NULL where the file was not
-- looked at since the row holds it. `scan_run.named_songs` counts the songs the
-- current or last scan wrote names into; the stored run starts at 0.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0140 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- three columns and delete this version; every row is kept, and the names
-- already written into songs stay there. The rest of that file goes on down to
-- v0.50.0. CHANGELOG.md names the version that runs it.

ALTER TABLE library_settings
    ADD COLUMN tag_music_files INTEGER NOT NULL DEFAULT 0 CHECK (tag_music_files IN (0, 1));

ALTER TABLE track_files
    ADD COLUMN names_mark BLOB CHECK (names_mark IS NULL OR length(names_mark) = 32);

ALTER TABLE scan_run ADD COLUMN named_songs INTEGER NOT NULL DEFAULT 0;
