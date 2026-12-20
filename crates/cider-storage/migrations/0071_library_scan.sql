-- First-run library scan & in-place adoption (#616, epic #604, ADR 0034 §7).
--
-- Two STRICT tables land together in one migration (the 0053 `cleanup_settings`
-- + `cleanup_runs` precedent): the singleton `scan_run` and the per-unit
-- `scan_review_item` queue.
--
-- `scan_run` is a singleton settings row (`CHECK (id = 1)`, the
-- `download_settings` / `cleanup_settings` / `setup_settings` idiom). The
-- singleton *is* the single-flight guard: a start transitions to `running` only
-- via a conditional update gated on the current state not already being
-- `running` (the shipped rows-affected check), so two scans cannot run at once
-- by construction. `cursor` is the resumable durable stamp — opaque JSON
-- (`{root_folder_id, unit_offset}`) storage never interprets; on a restart with
-- `state = 'running'` the engine resumes from it rather than redoing completed
-- work. The counters are the run summary the API surfaces. All timestamps are
-- i64 Unix seconds supplied by the caller.
--
-- `scan_review_item` holds one row per unmatched *match unit* (ADR 0034 §4) —
-- keyed on the unit path (movie file / series directory / album directory), so
-- an unmatched 24-episode series is ONE row, not 24. `path` is `UNIQUE`, which
-- both makes a re-scan idempotent and doubles as the per-unit resume record
-- (§7). A `no-match` unit is a row with `candidates = '[]'` — it still appears
-- on the review screen (skip-only, no dropdown) and its presence stops a restart
-- re-searching it. `parsed_guess` (the `LibraryName` parse output) and
-- `candidates` (the ranked `NeedsReview` list) are opaque JSON TEXT the API owns
-- and storage never interprets (the `cleanup_runs.report` precedent).

CREATE TABLE IF NOT EXISTS scan_run (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    state         TEXT    NOT NULL DEFAULT 'idle'
                    CHECK (state IN ('idle','running','paused','completed','cancelled','failed')),
    started_at    INTEGER,
    finished_at   INTEGER,
    cursor        TEXT,
    total_seen    INTEGER NOT NULL DEFAULT 0,
    confident     INTEGER NOT NULL DEFAULT 0,
    needs_review  INTEGER NOT NULL DEFAULT 0,
    no_match      INTEGER NOT NULL DEFAULT 0,
    error         TEXT,
    updated_at    INTEGER
) STRICT;

INSERT INTO scan_run (id) VALUES (1);

CREATE TABLE IF NOT EXISTS scan_review_item (
    id            INTEGER PRIMARY KEY,
    media_type    TEXT    NOT NULL CHECK (media_type IN ('movie','series','music')),
    path          TEXT    NOT NULL UNIQUE,
    parsed_guess  TEXT,
    candidates    TEXT    NOT NULL DEFAULT '[]',
    state         TEXT    NOT NULL DEFAULT 'pending'
                    CHECK (state IN ('pending','adopted','skipped')),
    created_at    INTEGER NOT NULL,
    resolved_at   INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_scan_review_item_state_id
    ON scan_review_item (state, id);
