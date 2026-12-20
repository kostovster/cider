-- Users table — the auth foundation's account records.
--
-- Timestamps are Unix seconds (INTEGER); the storage layer is clockless,
-- so callers supply `created_at` / `last_login_at`. `role` is constrained
-- to the two values the auth layer recognises.

CREATE TABLE IF NOT EXISTS users (
    id            INTEGER PRIMARY KEY,
    username      TEXT    NOT NULL UNIQUE,
    password_hash TEXT    NOT NULL,
    role          TEXT    NOT NULL CHECK (role IN ('admin', 'user')),
    created_at    INTEGER NOT NULL,
    last_login_at INTEGER
) STRICT;
