-- Jellyfin library-refresh settings (ADR 0033 §2.7, #606), stored in the
-- database from the start like `plex_settings` (migration 0063, ADR 0031): the
-- operator connects a Jellyfin server in the Settings UI, and there is no TOML
-- block to move.
--
-- `jellyfin_settings` is a singleton row (`CHECK (id = 1)`) seeded unconfigured:
-- the URL and API key are absent, so no Jellyfin library is refreshed. The
-- `api_key` is encrypted at rest via the ADR 0018 `Encryptor` (`api_key_enc`
-- BLOB), like every other stored credential; the repo decrypts it on read.
-- There is no library selection: each Jellyfin library's type maps to cider's
-- media type when it is refreshed. `updated_at` is i64 Unix seconds.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 87 from `_sqlx_migrations` and drop the table, in one transaction;
-- every other setting is kept. RUNBOOK.md "Soft rollback to v0.42.0 (0087)".

CREATE TABLE jellyfin_settings (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    url         TEXT,
    api_key_enc BLOB,
    updated_at  INTEGER
) STRICT;

INSERT INTO jellyfin_settings (id) VALUES (1);
