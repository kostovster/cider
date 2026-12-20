-- When the library scan last judged a review row on its own.
--
-- Every row the scan writes carries the time it judged the row's unit;
-- `auto_judged_at` is NULL on a row no automatic judgement has seen since the
-- scan began adopting the music folders its files prove. ciderd judges each
-- pending music row with it NULL once, at boot, and stamps it.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 112 from `_sqlx_migrations` and drop the column in one transaction
-- (RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0112)"); every review row is
-- kept.

ALTER TABLE scan_review_item ADD COLUMN auto_judged_at INTEGER;
