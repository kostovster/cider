-- A season and an album count the automatic searches in a row that missed a
-- source they would have asked.
--
-- `missed_source_searches` counts, up to 2, the item's loop searches in a row
-- that missed a source: one sat out for a rate limit or for timeouts, or was
-- asked and rate limited the search, timed out or was cut short. A search
-- that found nothing while it missed a source counts its empty cycle only
-- once the item's two searches before it missed one too; a search that found
-- nothing and missed none sets it back to 0. Every season and album starts
-- at 0.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0123)" through its 0123
-- steps, which delete this version, delete each stored search outcome no
-- source could answer (an older version cannot read its reason) and drop the
-- two columns; every season, album and other outcome is kept.

ALTER TABLE seasons ADD COLUMN missed_source_searches INTEGER NOT NULL DEFAULT 0;
ALTER TABLE albums ADD COLUMN missed_source_searches INTEGER NOT NULL DEFAULT 0;
