-- Failed-download reconciliation policy moves from the `[reconcile]` TOML block
-- into the database (ADR 0031, epic #563) so the operator tunes the loop in the
-- Settings UI and a change applies without an SSH + restart, mirroring
-- `download_settings` (migration 0059) / `cleanup_settings`.
--
-- ADR 0031 §9 rules reconcile a **standalone** settings row (not folded into
-- `download_settings`): reconcile owns its own background loop and its own
-- validators, so it maps to its own domain row and `/api/reconcile-settings`
-- endpoint, applying the locked per-domain-row principle uniformly.
--
-- `reconcile_settings` is a singleton row (`CHECK (id = 1)`) seeded with the
-- shipped defaults the TOML block carried: the loop enabled on a 60s cadence, a
-- 1-hour stall TTL, a 5-minute removal grace, a 6-hour Soulseek removal grace
-- (#522), failed-grab removal on, a 1-hour orphan `.tmp` age floor, and a 1-hour
-- orphan-sweep cadence. Interval floor/zero-reject validation stays at the write
-- boundary (ADR 0031 §6), not in the schema. All durations and timestamps are
-- i64 Unix seconds.

CREATE TABLE IF NOT EXISTS reconcile_settings (
    id                          INTEGER PRIMARY KEY CHECK (id = 1),
    reconcile_enabled           INTEGER NOT NULL DEFAULT 1,
    reconcile_interval_secs     INTEGER NOT NULL DEFAULT 60,
    stall_ttl_secs              INTEGER NOT NULL DEFAULT 3600,
    removal_grace_secs          INTEGER NOT NULL DEFAULT 300,
    soulseek_removal_grace_secs INTEGER NOT NULL DEFAULT 21600,
    remove_failed_from_client   INTEGER NOT NULL DEFAULT 1,
    orphan_tmp_min_age_secs     INTEGER NOT NULL DEFAULT 3600,
    orphan_sweep_interval_secs  INTEGER NOT NULL DEFAULT 3600,
    updated_at                  INTEGER
) STRICT;

INSERT INTO reconcile_settings (id) VALUES (1);
