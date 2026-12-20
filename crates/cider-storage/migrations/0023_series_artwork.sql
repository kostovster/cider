-- Series artwork — poster / backdrop URLs for the series list + detail hero
-- (#32), the TV twin of the movies 0012 `poster_url` / `backdrop_url` columns.
--
-- Both are the `Url` string form, NULL when the provider supplied none. They are
-- populated at add time from the metadata `SeriesDetail`; an existing series with
-- no artwork stays NULL until a metadata refresh re-populates it.
--
-- `series` is a STRICT table. SQLite supports `ALTER TABLE … ADD COLUMN` on a
-- STRICT table for a nullable column with no default, so each artwork column is
-- added in place — no table rebuild (that is only needed to drop / retype a
-- column, per the storage-drift runbook).

ALTER TABLE series ADD COLUMN poster_url TEXT;
ALTER TABLE series ADD COLUMN backdrop_url TEXT;
