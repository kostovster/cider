-- Download-client configuration — one row per configured download client.
--
-- v0.1 supports a single `kind` (qbittorrent). `auth_kind` selects between
-- subnet-trust (qBittorrent's "bypass auth for clients on localhost/subnet")
-- and password auth; `password_enc` holds an XChaCha20-Poly1305 blob (ADR
-- 0018) the repo encrypts on write and decrypts on read, so callers only
-- ever see plaintext.

CREATE TABLE IF NOT EXISTS download_clients (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL,
    kind         TEXT    NOT NULL,
    url          TEXT    NOT NULL,
    auth_kind    TEXT    NOT NULL,
    username     TEXT,
    password_enc BLOB,
    category     TEXT,
    enabled      INTEGER NOT NULL,
    created_at   INTEGER NOT NULL
) STRICT;
