-- A grab retired because its Usenet post is dead asks for its titles to be
-- searched again at once.
--
-- `retry_at_once` is 1 on a grab that ended `failed` because its post misses
-- too many articles on the provider, while each title it covered had fewer
-- than three such grabs in the day before: the movie, the episodes or the
-- album it covered are then searched again at the next tick instead of after
-- the re-search interval, and no `failed` history row backs them off. It is
-- written once, with the status, and never cleared: `finished_at` beside it
-- dates it. Every stored grab starts at 0.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0127)" through its 0127
-- steps, which drop the column, then delete this version; every grab is kept.

ALTER TABLE grab_history
    ADD COLUMN retry_at_once INTEGER NOT NULL DEFAULT 0 CHECK (retry_at_once IN (0, 1));
