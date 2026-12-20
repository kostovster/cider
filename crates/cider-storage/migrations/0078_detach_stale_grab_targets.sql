-- Grab and blocklist rows stop naming a title that is gone or that a later
-- title took over (#750).
--
-- Title ids are INTEGER PRIMARY KEY without AUTOINCREMENT, so SQLite gives the
-- next movie, series or album the highest freed id. `grab_history` and
-- `download_blocklist` name their title by a plain `(target_kind, target_id)`
-- pair (0037, 0056) that no foreign key follows, and until this release no
-- title delete touched them. A row typed to a deleted title is therefore read
-- as whichever title takes the id next: an open grab never closes and keeps
-- the newcomer gated from search, a terminal grab is claimed against the
-- newcomer, and a file delete can blocklist the wrong release. Title deletes
-- now retire and detach their title's rows (the repo deletes, same release);
-- this migration applies that same step to the rows earlier deletes left.
--
-- WHICH ROWS. A `grab_history` row is selected when
--   * it is typed to a movie, series or album id no row holds, or
--   * it is typed to a movie or series that was added after the grab
--     (`grabbed_at < added_at`): the id was reused and the grab belongs to the
--     title deleted before it. Albums record no added time, so an album row is
--     selected only when its album is gone.
-- A `download_blocklist` row is selected by the same two rules, reading
-- `blocklisted_at` for the grab time.
--
-- WHAT HAPPENS. One UPDATE per table. A selected grab still open (`grabbed`)
-- becomes `failed` with the reason 'its library title was deleted', the reason
-- a title delete records; every selected row, grab or blocklist, has
-- `target_kind` and `target_id` cleared together (the row readers reject a
-- row with only one of them set). No row is deleted: file rows and
-- `episode_history` reference grab rows. The release blocklist keeps every
-- entry, keyed by release, only its label loses the title.
--
-- CONSEQUENCE. A detached grab reads as untargeted. Its torrent may still sit
-- Completed on the download client (production removes imported and failed
-- torrents, so most are gone); the import loops skip a download whose newest
-- grab is terminal and untargeted, so such a torrent is left alone rather than
-- title-matched into whichever title now fits it. The deploy's dry run on a
-- copy of production saves the selected rows (id, kind, old target, client,
-- handle) so the operator can remove what is left on the client by hand.
--
-- GUARDS. Each guard inserts one boolean into a TEMP table column carrying a
-- CHECK constraint of the guard's name (the 0075 mechanism), so a false guard
-- fails this migration: the transaction rolls back, the database is untouched,
-- and ciderd refuses to start with the guard's name in the error. Checked after
-- the updates:
--   target_detach_rows_kept
--       `grab_history` and `download_blocklist` hold as many rows as before.
--   target_detach_no_half_set
--       no row in either table has exactly one of `target_kind` / `target_id`
--       set.
--   target_detach_no_open_orphan
--       no open grab is typed to a movie, series or album id no row holds.
--
-- ROLLBACK: the previous binary refuses to start once version 78 is recorded.
-- Restore the pre-upgrade snapshot, or keep the data with RUNBOOK.md's soft
-- rollback, which deletes the version-78 `_sqlx_migrations` row first. The
-- detached rows stay detached and the retired grabs stay failed; the previous
-- binary reads a detached row as untargeted.

CREATE TEMP TABLE target_detach_guard (
    target_detach_rows_kept      INTEGER NOT NULL DEFAULT 1
        CONSTRAINT target_detach_rows_kept CHECK (target_detach_rows_kept = 1),
    target_detach_no_half_set    INTEGER NOT NULL DEFAULT 1
        CONSTRAINT target_detach_no_half_set CHECK (target_detach_no_half_set = 1),
    target_detach_no_open_orphan INTEGER NOT NULL DEFAULT 1
        CONSTRAINT target_detach_no_open_orphan CHECK (target_detach_no_open_orphan = 1)
) STRICT;

CREATE TEMP TABLE target_detach_pre AS
SELECT (SELECT count(*) FROM grab_history)       AS grab_rows,
       (SELECT count(*) FROM download_blocklist) AS blocklist_rows;

UPDATE grab_history
   SET status = CASE WHEN status = 'grabbed' THEN 'failed' ELSE status END,
       failure_reason = CASE WHEN status = 'grabbed'
                             THEN 'its library title was deleted'
                             ELSE failure_reason END,
       target_kind = NULL,
       target_id = NULL
 WHERE (target_kind = 'movie'
        AND NOT EXISTS (SELECT 1 FROM movies m
                         WHERE m.id = grab_history.target_id
                           AND m.added_at <= grab_history.grabbed_at))
    OR (target_kind = 'series'
        AND NOT EXISTS (SELECT 1 FROM series s
                         WHERE s.id = grab_history.target_id
                           AND s.added_at <= grab_history.grabbed_at))
    OR (target_kind = 'album'
        AND NOT EXISTS (SELECT 1 FROM albums a WHERE a.id = grab_history.target_id));

UPDATE download_blocklist
   SET target_kind = NULL,
       target_id = NULL
 WHERE (target_kind = 'movie'
        AND NOT EXISTS (SELECT 1 FROM movies m
                         WHERE m.id = download_blocklist.target_id
                           AND m.added_at <= download_blocklist.blocklisted_at))
    OR (target_kind = 'series'
        AND NOT EXISTS (SELECT 1 FROM series s
                         WHERE s.id = download_blocklist.target_id
                           AND s.added_at <= download_blocklist.blocklisted_at))
    OR (target_kind = 'album'
        AND NOT EXISTS (SELECT 1 FROM albums a WHERE a.id = download_blocklist.target_id));

INSERT INTO target_detach_guard (target_detach_rows_kept)
SELECT (SELECT count(*) FROM grab_history) = grab_rows
   AND (SELECT count(*) FROM download_blocklist) = blocklist_rows
  FROM target_detach_pre;

INSERT INTO target_detach_guard (target_detach_no_half_set)
SELECT NOT EXISTS (SELECT 1 FROM grab_history
                    WHERE (target_kind IS NULL) <> (target_id IS NULL))
   AND NOT EXISTS (SELECT 1 FROM download_blocklist
                    WHERE (target_kind IS NULL) <> (target_id IS NULL));

INSERT INTO target_detach_guard (target_detach_no_open_orphan)
SELECT NOT EXISTS (
    SELECT 1 FROM grab_history g
     WHERE g.status = 'grabbed'
       AND ((g.target_kind = 'movie'
             AND NOT EXISTS (SELECT 1 FROM movies m WHERE m.id = g.target_id))
         OR (g.target_kind = 'series'
             AND NOT EXISTS (SELECT 1 FROM series s WHERE s.id = g.target_id))
         OR (g.target_kind = 'album'
             AND NOT EXISTS (SELECT 1 FROM albums a WHERE a.id = g.target_id))));

DROP TABLE target_detach_pre;
DROP TABLE target_detach_guard;
