-- Configured downloads directory for a download client (issue #446).
--
-- A Soulseek client reports only a remote folder name on a completed transfer;
-- the import pipeline keys off `content_path`, so the client reconstructs it as
-- `<downloads_dir>/<sanitised folder name>`. This column stores that host-side
-- directory. It is required for `kind = soulseek` (enforced at the REST write
-- boundary), but the column itself is nullable and additive so existing rows —
-- and every non-Soulseek client — backfill to `NULL` with no table rebuild.
--
-- SQLite STRICT tables accept `ADD COLUMN` (see 0025); a nullable column needs
-- no default.

ALTER TABLE download_clients ADD COLUMN downloads_dir TEXT;
