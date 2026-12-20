-- Webhook event-bus and background-loop cadence settings move from the
-- `[webhooks]` TOML block into the database (ADR 0031, epic #563) so the
-- operator tunes them in the Settings UI and a change applies without an SSH +
-- restart, mirroring `download_settings` (migration 0059) / `cleanup_settings`.
--
-- `webhooks_settings` is a singleton row (`CHECK (id = 1)`) seeded with the
-- shipped defaults the TOML block carried: 4 delivery workers, private targets
-- rejected (default-deny), a 15s import poll, a 15-minute RSS sync, a 4-hour RSS
-- re-check floor, and a 24-hour episode-sync horizon. `allow_private` is the
-- default-deny private-target policy. All durations and timestamps are i64 Unix
-- seconds.

CREATE TABLE IF NOT EXISTS webhooks_settings (
    id                        INTEGER PRIMARY KEY CHECK (id = 1),
    workers                   INTEGER NOT NULL DEFAULT 4,
    allow_private             INTEGER NOT NULL DEFAULT 0,
    import_poll_secs          INTEGER NOT NULL DEFAULT 15,
    rss_sync_secs             INTEGER NOT NULL DEFAULT 900,
    rss_min_recheck_secs      INTEGER NOT NULL DEFAULT 14400,
    episode_sync_horizon_secs INTEGER NOT NULL DEFAULT 86400,
    updated_at                INTEGER
) STRICT;

INSERT INTO webhooks_settings (id) VALUES (1);
