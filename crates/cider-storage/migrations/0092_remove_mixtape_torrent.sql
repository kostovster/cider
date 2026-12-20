-- Delete every indexer of the removed `mixtape_torrent` kind.
--
-- No build can search one any more: a stored row would only be re-probed as
-- `unsupported` and listed in Settings forever. Its `tracker_sessions` row goes
-- with it (ON DELETE CASCADE). `grab_history` and `download_blocklist` name an
-- indexer by its label, not its id, so a row naming one keeps that label as
-- history; a blocklist entry still suppresses its release until the operator
-- clears it.
--
-- ROLLBACK: restore the pre-upgrade snapshot to get a deleted row back. Or,
-- with ciderd stopped, delete version 92 from `_sqlx_migrations` (RUNBOOK.md
-- "Soft rollback to v0.48.2 (0088)"); the deleted rows stay deleted, and an
-- older image re-adds a MixtapeTorrent indexer only by hand.

DELETE FROM indexers WHERE kind = 'mixtape_torrent';
