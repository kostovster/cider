-- Request users — the Plex accounts that sign in to request media
-- (Phase 7 / Seerr replacement).
--
-- `plex_user_id` is the stable Plex SSO identifier and the natural key, so it
-- is UNIQUE: an account maps to at most one row, and `find_or_create_by_plex`
-- upserts on it. `plex_username` / `email` / `thumb_url` are profile data
-- refreshed on each sign-in. `auto_approve` is an INTEGER bool (STRICT tables
-- have no BOOLEAN type) defaulting to 0 (false) — a new user's requests start
-- pending until an admin blesses them. The `*_seen_at` columns are i64
-- Unix-second timestamps the clockless storage layer takes from its caller.

CREATE TABLE IF NOT EXISTS request_users (
    id            INTEGER PRIMARY KEY,
    plex_user_id  INTEGER NOT NULL UNIQUE,
    plex_username TEXT    NOT NULL,
    email         TEXT,
    thumb_url     TEXT,
    auto_approve  INTEGER NOT NULL DEFAULT 0,
    first_seen_at INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL
) STRICT;
