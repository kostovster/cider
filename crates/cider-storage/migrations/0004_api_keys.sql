-- API keys table — long-lived programmatic credentials per user.
--
-- Only the hash of the key is stored; `prefix` is the non-secret leading
-- fragment shown in the UI so the operator can identify a key without
-- revealing it. `user_id` cascades on user deletion.

CREATE TABLE IF NOT EXISTS api_keys (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    key_hash     TEXT    NOT NULL,
    prefix       TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_api_keys_user_id ON api_keys (user_id);
