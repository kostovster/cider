-- Sessions table — server-side session records keyed by an opaque id.
--
-- `user_id` cascades on user deletion so logging out a removed account is
-- automatic. Indices back the two hot access paths: per-user lookups
-- (e.g. revoke-all) and the expiry GC sweep (`delete_expired`).

CREATE TABLE IF NOT EXISTS sessions (
    id           TEXT    PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    csrf_token   TEXT    NOT NULL,
    user_agent   TEXT,
    ip           TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions (user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions (expires_at);
