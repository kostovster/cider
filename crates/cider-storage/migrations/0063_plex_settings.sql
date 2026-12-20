-- Plex library-refresh settings move from the `[plex]` TOML block into the
-- database (ADR 0031, epic #563) so the operator connects Plex in the Settings
-- UI and a token rotation applies without an SSH + restart, mirroring
-- `download_settings` (migration 0059) / `cleanup_settings`.
--
-- `plex_settings` is a singleton row (`CHECK (id = 1)`) seeded with the same
-- safe-by-default the TOML block carried: the URL and token are absent, so the
-- post-import library refresh is skipped (unconfigured) exactly as a missing
-- `[plex]` block does today. The `token` is encrypted at rest via the ADR 0018
-- `Encryptor` (`token_enc` BLOB), like every other stored credential; the repo
-- decrypts it transparently on read. The three section names are plaintext.
-- All timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS plex_settings (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    url            TEXT,
    token_enc      BLOB,
    movies_section TEXT,
    series_section TEXT,
    music_section  TEXT,
    updated_at     INTEGER
) STRICT;

INSERT INTO plex_settings (id) VALUES (1);
