-- Persisted download-client health, mirroring the indexer health columns.
--
-- A `/api/download-clients/{id}/test` probe records its outcome on the row so
-- the Settings → Connections list can show a health pill without re-probing:
-- `last_health_check_at` (probe time), `health` (the wire status string), and
-- `last_error` (the failure detail, `NULL` on a healthy probe). All three are
-- nullable and start `NULL` — a client that has never been probed reads as
-- "unknown", never a fabricated status.
--
-- SQLite STRICT tables accept `ADD COLUMN` (see 0025); nullable columns need no
-- default, so existing rows backfill to `NULL` with no table rebuild.

ALTER TABLE download_clients ADD COLUMN last_health_check_at INTEGER;
ALTER TABLE download_clients ADD COLUMN health TEXT;
ALTER TABLE download_clients ADD COLUMN last_error TEXT;
