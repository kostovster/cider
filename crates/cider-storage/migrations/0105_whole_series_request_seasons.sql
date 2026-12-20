-- A series behind an approved whole-series request monitors every regular
-- season and its episodes.
--
-- For each series an approved request with no season list names, every regular
-- season (number above 0) and every episode of one is monitored. The Specials
-- and every other series stay as they are. Each flag turned on records a
-- `remonitored` activity event through the 0082 triggers. A no-op when run
-- again.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0105)", which
-- deletes this version and keeps the flags as they are.

UPDATE seasons
SET monitored = 1
WHERE monitored = 0
  AND number > 0
  AND series_id IN (
      SELECT series.id
      FROM series
      JOIN requests ON requests.target_kind = 'series'
                   AND requests.target_tvdb_id = series.tvdb_id
      WHERE requests.status = 'approved'
        AND requests.season_partial IS NULL
  );

UPDATE episodes
SET monitored = 1
WHERE monitored = 0
  AND season_id IN (
      SELECT seasons.id
      FROM seasons
      JOIN series ON series.id = seasons.series_id
      JOIN requests ON requests.target_kind = 'series'
                   AND requests.target_tvdb_id = series.tvdb_id
      WHERE seasons.number > 0
        AND requests.status = 'approved'
        AND requests.season_partial IS NULL
  );
