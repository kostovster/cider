-- Calendar feed tokens — operator-level credentials authorising the public
-- `GET /api/calendar.ics` iCal feed (#31). Calendar apps cannot send an
-- `X-API-Key` header, so the feed authenticates by a dedicated revocable token
-- carried in the query string. This is deliberately NOT the user-scoped
-- `api_keys` table (migration 0004): a calendar token is an operator-level
-- credential with its own lifecycle (expiry + revoke) and no owning user.
--
-- Only a hash of the token is stored (the same HMAC-SHA256 fingerprint the
-- api-key path uses, ADR 0017); the plaintext is shown once at create time and
-- never persisted. `prefix` is the non-secret lookup fragment indexed for the
-- verification candidate set so a presented token is matched without an O(n)
-- scan, then constant-time HMAC-compared. `expires_at` is NULL for no expiry;
-- `revoked` is a soft-delete so a leaked token can be killed without losing the
-- audit row. All timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS calendar_tokens (
    id           INTEGER PRIMARY KEY,
    prefix       TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL,
    name         TEXT,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER,
    expires_at   INTEGER,
    revoked      INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX IF NOT EXISTS idx_calendar_tokens_prefix ON calendar_tokens (prefix);
