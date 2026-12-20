-- Requests — one user ask for a movie or a series (Phase 7 / Seerr
-- replacement).
--
-- `request_user_id` cascades on user deletion so a removed request user's
-- history goes with them. `target_kind` is the `RequestTargetKind::as_str()`
-- storage-contract string (`movie` / `series`); `target_tmdb_id` /
-- `target_tvdb_id` are the external ids (a movie carries tmdb only, a series a
-- tvdb plus an optional tmdb cross-reference), NULL when not applicable.
-- `status` is the `RequestStatus::as_str()` lifecycle string. `season_partial`
-- is a JSON array of season numbers (the `SeasonPartial` set) for a
-- partial-series request, NULL for a whole-series / movie request. The `*_at`
-- columns are i64 Unix-second timestamps; `decided_at` / `decided_by` /
-- `decline_reason` are NULL until an admin acts (`decided_by` references the
-- deciding request user). Indices back the pending-queue scan and per-user
-- history listing, both ordered by `created_at`.

CREATE TABLE IF NOT EXISTS requests (
    id              INTEGER PRIMARY KEY,
    request_user_id INTEGER NOT NULL REFERENCES request_users(id) ON DELETE CASCADE,
    target_kind     TEXT    NOT NULL,
    target_tmdb_id  INTEGER,
    target_tvdb_id  INTEGER,
    status          TEXT    NOT NULL,
    season_partial  TEXT,
    created_at      INTEGER NOT NULL,
    decided_at      INTEGER,
    decided_by      INTEGER REFERENCES request_users(id) ON DELETE SET NULL,
    decline_reason  TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS idx_requests_user_created
    ON requests (request_user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_requests_status_created
    ON requests (status, created_at);
