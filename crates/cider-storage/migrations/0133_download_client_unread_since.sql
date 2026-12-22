-- Each download client stores since when cider cannot read its queue.
--
-- `unread_since` is empty while cider can: it is set once every read of the
-- client's queue has failed for a minute, to when the first of them failed,
-- and emptied by the next read that succeeds. It stays across a restart, which
-- nothing else that records an outage does.
--
-- The refusal of an address that cider may not reach was stored by a check of
-- its own, which never took it back. Reading the queue meets the same refusal,
-- so each such client starts as one not read yet and has its state again
-- within a minute. Every other stored verdict, a Test's included, is kept.
--
-- ROLLBACK: an older image does not read this column. Restore the pre-upgrade
-- snapshot, or, with ciderd stopped, run only the 0133 steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which clear the verdict on each
-- client that cider cannot read, since only a Test would clear it there, then
-- drop the column and delete this version. The rest of that file goes on down
-- to v0.50.0. CHANGELOG.md names the version that runs it.

ALTER TABLE download_clients ADD COLUMN unread_since INTEGER;

UPDATE download_clients
   SET health = NULL, last_error = NULL
 WHERE health = 'unhealthy' AND last_error GLOB 'download-client url *';
