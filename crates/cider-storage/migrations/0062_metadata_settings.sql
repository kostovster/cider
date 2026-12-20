-- Movie/series/music metadata-provider settings move from the `[metadata.*]`
-- TOML blocks into the database (ADR 0031, epic #563) so the operator sets the
-- provider keys in the Settings UI and a rotation applies without an SSH +
-- restart, mirroring `download_settings` (migration 0059) / `cleanup_settings`.
--
-- `metadata_settings` is a singleton row (`CHECK (id = 1)`) seeded with the same
-- safe-by-default the TOML blocks carried: both provider keys are absent and the
-- MusicBrainz User-Agent is unset, so the movie / series / music surfaces fail
-- closed (unconfigured) exactly as a missing TOML block does today — the absence
-- now surfaces in a Settings card instead of a missing file. `tmdb_region`
-- carries the shipped `US` default.
--
-- The two provider keys are encrypted at rest via the ADR 0018 `Encryptor`
-- (`tmdb_api_key_enc` / `tvdb_api_key_enc` BLOBs), exactly as indexer and
-- download-client credentials are; the repo decrypts them transparently on read.
-- MusicBrainz uses no API key — its `user_agent` is not a secret (it travels on
-- every request), so it is a plaintext column. The `[metadata.*].base_url`
-- wiremock overrides stay TOML-only (ADR 0031 §7: a test escape hatch, never
-- operator-facing), so they are deliberately not migrated. All timestamps are
-- i64 Unix seconds.

CREATE TABLE IF NOT EXISTS metadata_settings (
    id                     INTEGER PRIMARY KEY CHECK (id = 1),
    tmdb_api_key_enc       BLOB,
    tmdb_region            TEXT NOT NULL DEFAULT 'US',
    tvdb_api_key_enc       BLOB,
    musicbrainz_user_agent TEXT,
    updated_at             INTEGER
) STRICT;

INSERT INTO metadata_settings (id) VALUES (1);
