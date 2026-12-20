-- Album cover art — the Cover Art Archive release-group front-cover URL for the
-- album grid tile and the album detail hero (#276), the music twin of the movie
-- 0012 `poster_url` column.
--
-- The `front-500` variant URL is a pure derivation of the album `mb_id` (no
-- network fetch), stored once so every read path shares one canonical value. It
-- is populated at album create and re-populated lazily on rescan / refresh; an
-- existing album with no derived URL stays NULL until refreshed. There is no
-- backfill in this migration — deriving on the next rescan keeps the migration
-- network-free and idempotent.
--
-- `albums` is a STRICT table. SQLite supports `ALTER TABLE … ADD COLUMN` on a
-- STRICT table for a nullable column with no default, so the column is added in
-- place — no table rebuild (that is only needed to drop / retype a column, per
-- the storage-drift runbook).

ALTER TABLE albums ADD COLUMN cover_art_url TEXT;
