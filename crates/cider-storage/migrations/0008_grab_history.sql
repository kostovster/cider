-- Grab history — one row per release pushed to a download client.
--
-- A grab records what was sent (title, the content-derived release id, the
-- source indexer label, the resolved category), which download client took
-- it, the resulting handle (the client-side external id, e.g. a qBittorrent
-- info-hash), an optional free-form media target hint, and the grab status.
-- No secrets are stored: the download URL itself is not persisted, only the
-- stable content-derived `release_id` and human-facing label fields.

CREATE TABLE IF NOT EXISTS grab_history (
    id                INTEGER PRIMARY KEY,
    release_id        TEXT    NOT NULL,
    title             TEXT    NOT NULL,
    indexer           TEXT,
    download_client   INTEGER NOT NULL,
    external_id       TEXT,
    target            TEXT,
    status            TEXT    NOT NULL,
    grabbed_at        INTEGER NOT NULL
) STRICT;
