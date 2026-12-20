-- Every library file row records the grab it landed from (#687).
--
-- A file delete may blocklist the release the file came from (#674). With no
-- link on the row, the delete inferred that release: a movie's or album's
-- newest imported grab, an episode's newest landed `Grabbed` row. That names
-- the wrong release once a movie, album or episode holds files from more than
-- one landed release (an upgrade kept beside the original, an album completed
-- by a second release, a dual-version episode). The import now stores the grab
-- on the row it writes, and the delete reads it first.
--
-- The column is nullable, has no default and no ON DELETE action, like
-- `episode_history.grab_id` (0056). NULL means no grab is known: every row that
-- exists when this migration runs (nothing is backfilled, since a backfill
-- could only repeat the inference), and every row a path without a grab writes
-- (the library scan, a manual movie import, an album rescan, cider-migrate, an
-- untargeted download). ADD COLUMN on these STRICT tables needs no rebuild: a
-- REFERENCES column with a NULL default is accepted with enforcement on and no
-- existing row can violate it.
--
-- FOREIGN KEY CONSEQUENCE: file rows now reference `grab_history`, and the pool
-- enforces foreign keys, so deleting a grab row that a file row names fails.
-- Nothing deletes grab rows today. Anything that later prunes or rewrites grab
-- history must detach the file rows by UPDATE (`SET grab_id = NULL`) first; it
-- must never delete a file row to free a grab.
--
-- No index on the column: the delete reads the link through the file row's own
-- id, and SQLite cannot DROP COLUMN an indexed column, which the soft rollback
-- below relies on.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, to keep what was recorded
-- since, RUNBOOK.md "Track identity rebuild (0075): soft rollback keeps the
-- data" drops the three columns and deletes version 77 before undoing 0075: the
-- links are lost, every file row is kept.

ALTER TABLE movie_files ADD COLUMN grab_id INTEGER REFERENCES grab_history(id);
ALTER TABLE episode_files ADD COLUMN grab_id INTEGER REFERENCES grab_history(id);
ALTER TABLE track_files ADD COLUMN grab_id INTEGER REFERENCES grab_history(id);
