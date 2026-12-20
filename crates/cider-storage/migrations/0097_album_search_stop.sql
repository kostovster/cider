-- An album whose automatic search keeps failing stops: after six failures
-- since its last import, or one download of it that brought nothing new, the
-- music loop leaves it for the operator. Nothing stores the stop; it is read
-- from the history each time. Three facts are added for that read.
--
-- `albums.search_resumed_at` is when the operator last asked for the album to
-- be searched again (NULL: never). Failures before it no longer count, for the
-- stop and for the failure backoff alike.
--
-- `track_history.setup_failure` is 1 on the `failed` rows the loop writes for
-- a grab that failed before it was sent for a reason outside the copy: the
-- download client unreachable or refusing cider, no client able to take the
-- release, a failed indexer fetch, a storage fault. Those rows still back the
-- album off, but they never count toward the stop. Every earlier row is 0.
--
-- `idx_grab_history_target` serves the loop's per-album read of the album's
-- failed grabs.
--
-- Every album with a failure since its last import is resumed now, so the
-- failures recorded before this upgrade stop nothing; that also clears their
-- backoff, and the artist's search cadence paces their next searches.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.48.2 (0088)", which deletes this version,
-- drops the index and drops both columns; every row is kept.

ALTER TABLE albums ADD COLUMN search_resumed_at INTEGER;

ALTER TABLE track_history ADD COLUMN setup_failure INTEGER NOT NULL DEFAULT 0
    CHECK (setup_failure IN (0, 1));

CREATE INDEX idx_grab_history_target ON grab_history (target_kind, target_id);

UPDATE albums SET search_resumed_at = unixepoch()
 WHERE EXISTS (
     SELECT 1 FROM track_history th
       JOIN tracks t ON t.id = th.track_id
      WHERE t.album_id = albums.id
        AND th.kind = 'failed'
        AND NOT EXISTS (
            SELECT 1 FROM track_history imported
              JOIN tracks it ON it.id = imported.track_id
             WHERE it.album_id = albums.id
               AND imported.kind = 'imported'
               AND th.created_at <= imported.created_at));
