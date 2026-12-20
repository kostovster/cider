-- A library-scan review row's kept refusal names the candidate it was refused
-- for and each file's cause.
--
-- 0089 kept a refused Apply's sentence and time, but not which candidate was
-- refused, nor why each file stayed out: the sentence names at most three files
-- per cause. The review screen marks the refused candidate and lists each
-- file's cause.
--
-- `last_refusal_candidate` is the candidate id the Apply named;
-- `last_refusal_files` is a JSON array of `{file, reason}`, `[]` for a refusal
-- that names no file. The CHECKs keep them set together with `last_refusal`, so
-- all four refusal columns are set or all are NULL. Refusals kept before this
-- migration name no candidate, so they are cleared first.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 101 from `_sqlx_migrations` and drop `last_refusal_files`, then
-- `last_refusal_candidate`, in one transaction (RUNBOOK.md "Soft rollback to
-- v0.50.0 (0100, 0101)"); every review row and its refusal sentence are kept.

UPDATE scan_review_item SET last_refusal = NULL, last_refusal_at = NULL;
ALTER TABLE scan_review_item ADD COLUMN last_refusal_candidate TEXT
    CHECK ((last_refusal_candidate IS NULL) = (last_refusal IS NULL));
ALTER TABLE scan_review_item ADD COLUMN last_refusal_files TEXT
    CHECK ((last_refusal_files IS NULL) = (last_refusal IS NULL));
