-- Per-download-client remote (container) → local (host) path mappings.
--
-- Download clients report download paths as seen from inside their own
-- container (`/downloads/<torrent>`); cider runs on the host, where those
-- bytes may live under a different prefix. `path_mappings` holds a JSON array
-- of `{"remote": "...", "local": "..."}` prefix pairs the decode layer applies
-- to each reported `save_path` / `content_path`. An empty array (the default,
-- and the value backfilled onto existing rows) is a pure no-op, so single-host
-- installs are unaffected.

ALTER TABLE download_clients
    ADD COLUMN path_mappings TEXT NOT NULL DEFAULT '[]';
