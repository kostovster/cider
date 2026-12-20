-- Seasons — the seasons of a series (Phase 5).
--
-- One row per season. `number` is the season number (`0` for specials);
-- `UNIQUE(series_id, number)` makes a season appear at most once within its
-- series. `monitored` is an INTEGER bool.
--
-- `series_id` → series ON DELETE CASCADE: deleting a series removes its
-- seasons (and, transitively, the episodes that cascade from each season).
-- The (series_id, number) UNIQUE auto-index also serves the per-series season
-- listing without a full-table scan.

CREATE TABLE IF NOT EXISTS seasons (
    id        INTEGER PRIMARY KEY,
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    number    INTEGER NOT NULL,
    monitored INTEGER NOT NULL,
    UNIQUE (series_id, number)
) STRICT;
