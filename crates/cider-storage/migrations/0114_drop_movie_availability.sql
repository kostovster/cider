-- A movie no longer carries a per-title availability choice: its search opens
-- on its first release, the earliest of its stored cinema, digital and
-- physical dates, the same for every movie. `movies.availability_min` goes.
--
-- A column drop, never a table rebuild: migrations run with foreign keys on
-- inside one transaction, where `PRAGMA foreign_keys=OFF` does nothing, so a
-- `DROP TABLE movies` would cascade away every movie file and history row and
-- clear every grab's, blocklist entry's and refusal's movie.
--
-- MOVIE TRIGGERS: dropping a column rewrites no trigger, so the two
-- `activity_event` triggers on `movies` stay as they are, and so do the
-- movie indexes, none of which names the column.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0114)" through its 0114 steps,
-- which delete this version and rebuild `movies` with the column back in its
-- old place, every movie on `in_cinemas`; every row is kept.

ALTER TABLE movies DROP COLUMN availability_min;
