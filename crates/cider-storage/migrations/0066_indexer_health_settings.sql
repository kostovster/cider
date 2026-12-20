-- Background indexer health-reprobe cadence moves from the `[indexers]` TOML
-- block into the database (ADR 0031, epic #563) so the operator tunes it in the
-- Settings UI and a change applies without an SSH + restart, mirroring
-- `download_settings` (migration 0059) / `cleanup_settings`.
--
-- `indexer_health_settings` is a singleton row (`CHECK (id = 1)`) seeded with
-- the shipped default the TOML block carried: a 15-minute (900s) re-probe
-- cadence. The floor/zero-reject validation stays at the write boundary (ADR
-- 0031 §6), not in the schema. All durations and timestamps are i64 Unix
-- seconds.

CREATE TABLE IF NOT EXISTS indexer_health_settings (
    id                  INTEGER PRIMARY KEY CHECK (id = 1),
    health_reprobe_secs INTEGER NOT NULL DEFAULT 900,
    updated_at          INTEGER
) STRICT;

INSERT INTO indexer_health_settings (id) VALUES (1);
