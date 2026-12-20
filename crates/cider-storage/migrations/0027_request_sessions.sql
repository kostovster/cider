-- Request sessions — server-side session records for the Plex-SSO request
-- portal, keyed by an opaque random id (Phase 7).
--
-- `request_user_id` cascades on user deletion so removing a request user tears
-- down their live sessions automatically. `plex_token_enc` holds the user's
-- Plex auth token encrypted at rest via the ADR 0018 Encryptor (`nonce ||
-- ciphertext+tag`), so it is a BLOB, never plaintext TEXT — a live Plex token
-- is as sensitive as any stored credential. The `*_at` columns are i64
-- Unix-second timestamps; `user_agent` / `ip` are optional request metadata.
-- Indices back the two hot access paths: per-user lookups (revoke-all on a
-- user) and the expiry GC sweep.

CREATE TABLE IF NOT EXISTS request_sessions (
    id              TEXT    PRIMARY KEY,
    request_user_id INTEGER NOT NULL REFERENCES request_users(id) ON DELETE CASCADE,
    plex_token_enc  BLOB    NOT NULL,
    created_at      INTEGER NOT NULL,
    last_seen_at    INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL,
    user_agent      TEXT,
    ip              TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS idx_request_sessions_request_user_id
    ON request_sessions (request_user_id);
CREATE INDEX IF NOT EXISTS idx_request_sessions_expires_at
    ON request_sessions (expires_at);
