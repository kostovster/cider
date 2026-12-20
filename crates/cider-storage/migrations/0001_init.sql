-- Initial schema marker.
--
-- The actual domain tables (movies, series, requests, etc.) land in
-- subsequent migrations alongside the modules that own them. This
-- migration exists so the `sqlx::migrate!` macro has at least one file
-- to embed and so the embedded migrator is non-empty even on a fresh
-- workspace where no domain phase has shipped yet.

CREATE TABLE IF NOT EXISTS _meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT             NOT NULL
) STRICT;

INSERT INTO _meta (key, value) VALUES ('schema_seed', 'phase-2');
