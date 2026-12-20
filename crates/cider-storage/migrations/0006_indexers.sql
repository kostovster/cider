-- Indexer configuration — one row per configured tracker / search source.
--
-- The two `_enc` columns hold XChaCha20-Poly1305 blobs (ADR 0018): the
-- repo encrypts the API key and cookie on write and decrypts them on read,
-- so callers only ever see plaintext and the columns are useless without
-- `<data_dir>/instance_key`. `categories` is a JSON array of category
-- strings. `kind` is one of the indexer-backend discriminants.

CREATE TABLE IF NOT EXISTS indexers (
    id                   INTEGER PRIMARY KEY,
    name                 TEXT    NOT NULL,
    kind                 TEXT    NOT NULL,
    url                  TEXT    NOT NULL,
    api_key_enc          BLOB,
    cookie_enc           BLOB,
    categories           TEXT    NOT NULL,
    enabled              INTEGER NOT NULL,
    priority             INTEGER NOT NULL,
    created_at           INTEGER NOT NULL,
    last_health_check_at INTEGER,
    health               TEXT,
    last_error           TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS idx_indexers_enabled ON indexers (enabled);
