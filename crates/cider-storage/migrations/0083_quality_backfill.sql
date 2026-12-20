-- One pass that records the quality of music files imported before imports
-- classified them.
--
-- Before v0.39.0 a music import stored `track_files.quality` as NULL, and a NULL
-- quality never meets a cutoff, so those albums can never count as at their
-- cutoff. ciderd reads each such file once with the import's own classification
-- and writes the tier it finds, only where `quality` is still NULL, so a file an
-- import classified meanwhile keeps its value.
--
-- `quality_backfill` is a singleton job row (`CHECK (id = 1)`, the `scan_run`
-- idiom, ADR 0031). `state` goes `pending` -> `running` -> `completed`; ciderd
-- starts the pass at boot unless it is `completed`. `cursor` is the highest
-- `track_files.id` the pass has read: it moves forward with each committed
-- batch, so a restart resumes after it and a file that could not be read is
-- never read again. The counters are totals over the whole pass: `probed`
-- rows read, `filled` rows given a quality, `unreadable` rows whose file was
-- missing or could not be read. All timestamps are Unix seconds.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 83 from `_sqlx_migrations` and drop the table, in one transaction.
-- Qualities the pass wrote stay: they are the values an import writes. RUNBOOK.md
-- "Soft rollback to v0.39.0 (0082, 0083)".

CREATE TABLE quality_backfill (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    state       TEXT    NOT NULL DEFAULT 'pending'
                  CHECK (state IN ('pending', 'running', 'completed')),
    cursor      INTEGER NOT NULL DEFAULT 0,
    probed      INTEGER NOT NULL DEFAULT 0,
    filled      INTEGER NOT NULL DEFAULT 0,
    unreadable  INTEGER NOT NULL DEFAULT 0,
    started_at  INTEGER,
    finished_at INTEGER,
    updated_at  INTEGER
) STRICT;

INSERT INTO quality_backfill (id) VALUES (1);
