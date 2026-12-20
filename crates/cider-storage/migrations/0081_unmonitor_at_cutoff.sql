-- A movie, episode or album whose new download brings it to its quality
-- profile's cutoff is unmonitored by the import that landed it. The import gate
-- already refuses every later file once the cutoff is met (ADR 0009), so such an
-- item is as good as its profile will make it, and an unmonitored item is not
-- acquired again if its file is later deleted.
--
-- `download_settings.unmonitor_at_cutoff` is the operator's switch, read by the
-- import loops each tick. It is on (1) for every install, the one this migration
-- upgrades included: the behaviour was asked for, and the switch is the way out.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 81 from `_sqlx_migrations` and drop the column, in one transaction;
-- the rest of the download policy is kept, and every item the switch already
-- unmonitored stays unmonitored. RUNBOOK.md "Soft rollback to v0.38.0 (0081)".

ALTER TABLE download_settings ADD COLUMN unmonitor_at_cutoff INTEGER NOT NULL DEFAULT 1;
