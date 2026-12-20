-- Watched-media cleanup policy moves from the `[cleanup]` TOML block into the
-- database so the operator edits it in the UI and changes apply without an SSH
-- + restart (#343, supersedes the #332 TOML home).
--
-- `cleanup_settings` is a singleton row (`CHECK (id = 1)`) seeded with the same
-- safety defaults the TOML block carried: the job is disabled and report-only
-- for a fresh install, so nothing is ever deleted until the operator has read a
-- report and switched to execute mode. `cadence` is `daily` (fires at
-- `schedule_time`) or `weekly` (fires at `schedule_time` on `weekday`, where
-- 0 = Monday … 6 = Sunday). `required_watchers` is the number of *included*
-- Plex accounts that must have watched an item before it is eligible — the
-- watcher rule is now people, not a fraction. `watch_accounts` is the JSON list
-- of the accounts that count (`[{"id":1,"name":"kostovster"}, …]`); an account
-- absent from the list never gates a deletion. All timestamps are i64 Unix
-- seconds.
--
-- `cleanup_runs` persists the last N run reports (pruned by the repo) so the
-- report-only → execute loop closes in the UI: each row carries the run time,
-- the mode it ran under, and the full report as an opaque JSON blob the API
-- deserialises for display. The API owns the JSON shape; storage treats both
-- `watch_accounts` and `report` as opaque text.

CREATE TABLE IF NOT EXISTS cleanup_settings (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    enabled           INTEGER NOT NULL DEFAULT 0,
    report_only       INTEGER NOT NULL DEFAULT 1,
    cadence           TEXT    NOT NULL DEFAULT 'daily' CHECK (cadence IN ('daily', 'weekly')),
    schedule_time     TEXT    NOT NULL DEFAULT '05:00',
    weekday           INTEGER CHECK (weekday IS NULL OR (weekday BETWEEN 0 AND 6)),
    margin_hours      INTEGER NOT NULL DEFAULT 48,
    required_watchers INTEGER NOT NULL DEFAULT 2,
    watch_accounts    TEXT    NOT NULL DEFAULT '[]',
    updated_at        INTEGER
) STRICT;

INSERT INTO cleanup_settings (id) VALUES (1);

CREATE TABLE IF NOT EXISTS cleanup_runs (
    id      INTEGER PRIMARY KEY,
    ran_at  INTEGER NOT NULL,
    mode    TEXT    NOT NULL CHECK (mode IN ('report', 'execute')),
    report  TEXT    NOT NULL
) STRICT;
