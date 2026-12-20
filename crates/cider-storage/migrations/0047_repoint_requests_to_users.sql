-- no-transaction
-- Repoint requests.{request_user_id, decided_by} from request_users
-- to the unified `users` table, via the 0046 provenance mapping, as a STRICT
-- table rebuild (SQLite cannot alter a column's foreign key in place).
--
-- The `-- no-transaction` marker on line 1 (byte 0 — NO leading blank line or
-- BOM) is REQUIRED: sqlx checks `sql.starts_with("-- no-transaction")` and only
-- then runs this migration outside its usual per-migration transaction. The
-- PRAGMA foreign_keys toggle is a silent no-op inside a transaction, so any
-- leading byte would break the rebuild.
--
-- `requests_new` mirrors the FULL current `requests` shape — the 0028 columns
-- PLUS the 0029 snapshot columns (target_title / target_year / target_poster_url)
-- — changing only the two foreign keys. Step 0 drops a leftover `requests_new`
-- so a manual re-run after a mid-rebuild failure (possible precisely because
-- there is no enclosing transaction) starts clean.

DROP TABLE IF EXISTS requests_new;

PRAGMA foreign_keys=OFF;

CREATE TABLE requests_new (
    id                INTEGER PRIMARY KEY,
    request_user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    target_kind       TEXT    NOT NULL,
    target_tmdb_id    INTEGER,
    target_tvdb_id    INTEGER,
    status            TEXT    NOT NULL,
    season_partial    TEXT,
    created_at        INTEGER NOT NULL,
    decided_at        INTEGER,
    decided_by        INTEGER REFERENCES users(id) ON DELETE SET NULL,
    decline_reason    TEXT,
    target_title      TEXT    NOT NULL DEFAULT '',
    target_year       INTEGER,
    target_poster_url TEXT
) STRICT;

INSERT INTO requests_new (
    id, request_user_id, target_kind, target_tmdb_id, target_tvdb_id,
    status, season_partial, created_at, decided_at, decided_by, decline_reason,
    target_title, target_year, target_poster_url
)
SELECT
    r.id,
    (SELECT u.id FROM users u WHERE u.migrated_from_request_user_id = r.request_user_id),
    r.target_kind,
    r.target_tmdb_id,
    r.target_tvdb_id,
    r.status,
    r.season_partial,
    r.created_at,
    r.decided_at,
    (SELECT u.id FROM users u WHERE u.migrated_from_request_user_id = r.decided_by),
    r.decline_reason,
    r.target_title,
    r.target_year,
    r.target_poster_url
FROM requests r;

DROP TABLE requests;

ALTER TABLE requests_new RENAME TO requests;

CREATE INDEX IF NOT EXISTS idx_requests_user_created
    ON requests (request_user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_requests_status_created
    ON requests (status, created_at);

PRAGMA foreign_key_check;

PRAGMA foreign_keys=ON;
