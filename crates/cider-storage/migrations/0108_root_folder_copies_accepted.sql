-- A root folder records when the operator accepted that imports into it copy
-- instead of hard-linking, so Home stops listing it. NULL means not accepted:
-- every root folder starts there.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 108 from `_sqlx_migrations` and drop the column in one transaction
-- (RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0108)"); every root folder is
-- kept.

ALTER TABLE root_folders ADD COLUMN copies_accepted_at INTEGER;
