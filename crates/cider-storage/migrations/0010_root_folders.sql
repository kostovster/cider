-- Root folders — the filesystem roots a library's media lands under (Phase 4).
--
-- One row per registered root. `media_type` is the storage-contract string
-- from `MediaType::as_str()` (`movies`/`tv`/`music`). `path` is UNIQUE: a
-- single filesystem location backs at most one root. There is no default
-- root folder — the operator registers one before adding movies (SPEC 1.5).

CREATE TABLE IF NOT EXISTS root_folders (
    id         INTEGER PRIMARY KEY,
    path       TEXT    NOT NULL UNIQUE,
    media_type TEXT    NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;
