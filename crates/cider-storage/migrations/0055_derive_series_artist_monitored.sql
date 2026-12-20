-- Top-level `monitored` becomes a DERIVED aggregate, not stored user state.
--
-- A series is monitored iff any of its seasons is monitored; an artist is
-- monitored iff any of its albums is monitored (movies are untouched — a movie
-- has no children, so its `monitored` stays a stored leaf flag). The two stored
-- top-level columns therefore go away: every read now derives the value with an
-- `EXISTS` over the children (`seasons.monitored` / `albums.monitored`), and the
-- top-level "set monitored" write fans out to the children in one transaction.
--
-- SQLite refuses `DROP COLUMN` on an indexed column, so the per-column
-- `monitored` index is dropped first, then the column. `DROP COLUMN` is
-- STRICT-safe here (no FK / PK / generated-column depends on `monitored`), so
-- the canonical table-rebuild the auth reshape (0009) needed is unnecessary —
-- nothing but the dropped index referenced these columns.
--
-- Two child indexes back the new derived reads: the `EXISTS` correlation and
-- the `SUM(monitored)` album roll-up both filter children by parent id + the
-- monitored flag, so a composite `(parent_id, monitored)` index serves them
-- without a per-parent scan.

DROP INDEX IF EXISTS idx_series_monitored;
ALTER TABLE series DROP COLUMN monitored;

DROP INDEX IF EXISTS idx_artists_monitored;
ALTER TABLE artists DROP COLUMN monitored;

CREATE INDEX IF NOT EXISTS idx_seasons_series_monitored ON seasons (series_id, monitored);
CREATE INDEX IF NOT EXISTS idx_albums_artist_monitored ON albums (artist_id, monitored);
