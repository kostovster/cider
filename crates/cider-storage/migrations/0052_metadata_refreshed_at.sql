-- Metadata-refresh / art-backfill stamp (issue #289).
--
-- `metadata_refreshed_at` records the last time a library row's metadata was
-- re-fetched from its provider and re-stamped — whether that fetch found fresh
-- metadata (refresh + stamp) or a terminal provider not-found (stamp only). The
-- art-backfill loop treats a row with `poster_url IS NULL AND
-- metadata_refreshed_at IS NULL` as a never-refreshed candidate; a stamped row
-- (success or terminal not-found) leaves the candidate set for good.
--
-- Nullable, no default — matching the STRICT-table artwork precedent in
-- 0023_series_artwork.sql. A pre-#289 row (and every freshly-added row until its
-- first refresh) reads NULL, i.e. "never refreshed".

ALTER TABLE movies ADD COLUMN metadata_refreshed_at INTEGER;
ALTER TABLE series ADD COLUMN metadata_refreshed_at INTEGER;
