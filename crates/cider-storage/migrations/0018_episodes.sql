-- Episodes — the episodes of a season (Phase 5).
--
-- One row per episode. `series_id` is denormalised from the season so the
-- per-series read and the calendar query need no season join. `number` is the
-- episode number within its season; `UNIQUE(season_id, number)` makes an
-- episode appear at most once within its season. `absolute_number` is the
-- series-absolute number when the provider tracks one. `aired_at` is an i64
-- Unix-second timestamp, NULL when unknown. `monitored` is an INTEGER bool.
--
-- Foreign keys both ON DELETE CASCADE: `series_id` → series and `season_id` →
-- seasons. A series delete cascades through seasons to episodes; a direct
-- per-series cascade is also present so the denormalised link can never
-- outlive its series.
--
-- Indexes back the hot reads: `series_id` (per-series episode listing +
-- backlog scan), `aired_at` (the calendar query's `[start, end)` range scan
-- ordered by air date), and `monitored` (the monitored filter).

CREATE TABLE IF NOT EXISTS episodes (
    id              INTEGER PRIMARY KEY,
    series_id       INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    season_id       INTEGER NOT NULL REFERENCES seasons(id) ON DELETE CASCADE,
    number          INTEGER NOT NULL,
    absolute_number INTEGER,
    title           TEXT,
    aired_at        INTEGER,
    monitored       INTEGER NOT NULL,
    UNIQUE (season_id, number)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_episodes_series_id ON episodes (series_id);
CREATE INDEX IF NOT EXISTS idx_episodes_aired_at ON episodes (aired_at);
CREATE INDEX IF NOT EXISTS idx_episodes_monitored ON episodes (monitored);
