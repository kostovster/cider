-- When each grab's download ended: `grab_history.finished_at`, Unix seconds.
--
-- A grab leaves `grabbed` when its download is imported (by a loop or by hand)
-- or retired as failed for its own sake (the reconciler, the import loops);
-- each of those writes stamps the time. A grab retired because the operator
-- deleted its library title did not end by a download outcome and keeps NULL,
-- as an open grab does.
--
-- No earlier write recorded the end, so every grab that already ended, other
-- than a title delete's, is dated at its grab time.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.49.0 (0098, 0099)", which deletes this
-- version and drops the column; every grab is kept.

ALTER TABLE grab_history ADD COLUMN finished_at INTEGER;

UPDATE grab_history SET finished_at = grabbed_at
 WHERE status != 'grabbed'
   AND failure_reason IS NOT 'its library title was deleted';
