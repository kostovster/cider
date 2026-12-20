-- A library-scan review row keeps the last refused Apply.
--
-- A review Adopt that is refused (no file landed, a provider failure, a gone
-- folder) answered only the request that made it, so a refusal that came after
-- the router's 30 s limit, or to a tab that was closed, was lost, and the row
-- looked untried after a reload.
--
-- `last_refusal` is the refusal's operator sentence, `last_refusal_at` when it
-- was refused (Unix seconds); both are NULL on a row no Apply was refused for
-- (every row when this migration runs), and the CHECK keeps them set together.
-- The next refused Apply overwrites them.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 89 from `_sqlx_migrations` and drop the two columns, `last_refusal_at`
-- first (its CHECK names `last_refusal`), in one transaction (RUNBOOK.md "Soft
-- rollback to v0.48.2 (0088)"); every review row is kept.

ALTER TABLE scan_review_item ADD COLUMN last_refusal TEXT;
ALTER TABLE scan_review_item ADD COLUMN last_refusal_at INTEGER
    CHECK ((last_refusal IS NULL) = (last_refusal_at IS NULL));
