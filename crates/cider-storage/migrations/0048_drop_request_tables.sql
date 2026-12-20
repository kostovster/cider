-- Drop the now-unified request-portal tables and the transient provenance
-- column.
--
-- 0047 repointed `requests` onto `users`, so nothing references
-- `request_users` / `request_sessions` any more. Drop `request_sessions` first
-- (it has an FK to `request_users`), then `request_users`, then the transient
-- `migrated_from_request_user_id` column 0046 added — the repoint is complete,
-- so the provenance mapping is no longer needed. This is the one-way door: after
-- 0048 the request-portal identity lives entirely in `users`.

DROP TABLE IF EXISTS request_sessions;
DROP TABLE IF EXISTS request_users;

ALTER TABLE users DROP COLUMN migrated_from_request_user_id;
