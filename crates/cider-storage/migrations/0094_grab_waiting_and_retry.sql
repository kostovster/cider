-- Two grab_history columns, both NULL on every existing row.
--
-- `last_waiting_at` is the last time the reconciler read the grab waiting in
-- its client (queued, paused or relocating). `last_progress_at` records only the
-- last time the download's bytes advanced, and the stall clock starts at the
-- later of the two.
--
-- `timeout_retry_at` is when cider asked a Soulseek peer once more for the
-- files of the grab's batch whose transfer timed out. A grab gets that one
-- retry.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 94 from `_sqlx_migrations` and drop both columns, in one transaction
-- (RUNBOOK.md "Soft rollback to v0.48.2 (0088)"); every grab is kept.

ALTER TABLE grab_history ADD COLUMN last_waiting_at INTEGER;
ALTER TABLE grab_history ADD COLUMN timeout_retry_at INTEGER;
