-- The music quality pass 0083 tracked has finished, and nothing reads its job
-- row any more, so the table goes. Every quality the pass wrote stays in
-- `track_files`; a music file still without one keeps NULL, which never meets
-- a cutoff.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 109 from `_sqlx_migrations` and recreate the table with its one row
-- marked completed, in one transaction (RUNBOOK.md "Soft rollback to v0.50.0
-- (0100 to 0109)"), so the older image never starts the pass again.

DROP TABLE quality_backfill;
