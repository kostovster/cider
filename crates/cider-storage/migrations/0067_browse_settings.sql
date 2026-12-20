-- Filesystem-browse allowed roots move from the `[browse]` TOML block into the
-- database (ADR 0031, epic #563) so the operator names the roots in the Settings
-- UI and a change applies without an SSH + restart, mirroring `download_settings`
-- (migration 0059) / `cleanup_settings`.
--
-- ADR 0031 §3: browse roots are a config domain, not a data domain — the
-- operator's declared library roots — so they live in a settings row, not a
-- first-class entity table. `roots` is a JSON array in a TEXT column, opaque to
-- SQLite and stored opaquely here; the API layer owns (de)serialisation and validation, following the `cleanup_settings`
-- `watch_accounts` precedent.
--
-- `browse_settings` is a singleton row (`CHECK (id = 1)`) seeded with the same
-- safe-by-default the TOML block carried: an empty roots list, so the
-- `/api/fs/browse` directory picker exposes nothing until the operator names the
-- roots it may traverse. All timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS browse_settings (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    roots      TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER
) STRICT;

INSERT INTO browse_settings (id) VALUES (1);
