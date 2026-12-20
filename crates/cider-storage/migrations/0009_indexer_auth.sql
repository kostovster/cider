-- Tracker authentication reshape + persisted session store (ADR 0019).
--
-- The two fixed secret columns (`api_key_enc`, `cookie_enc`) give way to a
-- plaintext `auth_kind` discriminator (`AuthKind::as_str()`) plus a single
-- encrypted typed-credential blob `auth_secret_enc` — the ADR 0018 Encryptor
-- over serde_json of an `IndexerAuth`. Adding an auth method becomes a serde
-- struct the compiler checks, never another schema migration.
--
-- This is a CLEAN cutover (ADR 0019 §4): every current deployment carries
-- only no-auth rows, so all carried rows are set `auth_kind = 'none'`,
-- `auth_secret_enc = NULL`. It deliberately does NOT re-encrypt the old
-- `api_key_enc` / `cookie_enc` ciphertext: a pure-SQL migration cannot,
-- because the new blob is encrypted serde_json, not the bare encrypted bytes
-- the old columns held. A future credentialed deployment would need an
-- app-side keyed re-encode, not SQL.
--
-- SQLite STRICT tables get the canonical table-rebuild (create new → copy →
-- drop → rename), not in-place DROP COLUMN, so the change is atomic and
-- STRICT-safe. Every non-auth column is preserved verbatim from 0006.

CREATE TABLE indexers_new (
    id                   INTEGER PRIMARY KEY,
    name                 TEXT    NOT NULL,
    kind                 TEXT    NOT NULL,
    url                  TEXT    NOT NULL,
    auth_kind            TEXT    NOT NULL DEFAULT 'none',
    auth_secret_enc      BLOB,
    categories           TEXT    NOT NULL,
    enabled              INTEGER NOT NULL,
    priority             INTEGER NOT NULL,
    created_at           INTEGER NOT NULL,
    last_health_check_at INTEGER,
    health               TEXT,
    last_error           TEXT
) STRICT;

INSERT INTO indexers_new
    (id, name, kind, url, auth_kind, auth_secret_enc, categories,
     enabled, priority, created_at, last_health_check_at, health, last_error)
SELECT
    id, name, kind, url, 'none', NULL, categories,
    enabled, priority, created_at, last_health_check_at, health, last_error
FROM indexers;

DROP TABLE indexers;

ALTER TABLE indexers_new RENAME TO indexers;

CREATE INDEX IF NOT EXISTS idx_indexers_enabled ON indexers (enabled);

-- One live authenticated session per indexer, encrypted at rest (a live
-- cookie jar is as sensitive as the credential). ON DELETE CASCADE ties a
-- session's lifetime to its indexer.
CREATE TABLE tracker_sessions (
    indexer_id  INTEGER PRIMARY KEY REFERENCES indexers(id) ON DELETE CASCADE,
    session_enc BLOB    NOT NULL,
    expires_at  INTEGER,
    updated_at  INTEGER NOT NULL
) STRICT;
