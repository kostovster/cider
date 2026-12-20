-- Calendar-feed token policy moves from the `[calendar]` TOML block into the
-- database (ADR 0031, epic #563) so the operator sets it in the Settings UI and
-- a change applies without an SSH + restart, mirroring `download_settings`
-- (migration 0059) / `cleanup_settings`.
--
-- `calendar_settings` is a singleton row (`CHECK (id = 1)`) seeded with the same
-- safe-by-default the TOML block carried: `default_token_expiry_secs` is NULL,
-- meaning issued tokens never expire unless the create request supplies its own
-- expiry — a calendar subscription is long-lived, so no-expiry is the sane
-- default. All durations and timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS calendar_settings (
    id                        INTEGER PRIMARY KEY CHECK (id = 1),
    default_token_expiry_secs INTEGER,
    updated_at                INTEGER
) STRICT;

INSERT INTO calendar_settings (id) VALUES (1);
