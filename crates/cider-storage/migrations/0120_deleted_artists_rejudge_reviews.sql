-- The artists and albums the operator deletes are remembered as the operator's,
-- and every pending music review row is judged again.
--
-- `deleted_artists` holds the MusicBrainz id of each artist the operator
-- deleted, so the library scan's review pass never adopts a folder onto that
-- artist on its own; the operator's Adopt still can. The artist's deleted
-- release groups go with the artist from `deleted_release_groups`, so its own
-- id is what the pass reads for them. It starts empty.
--
-- `deleted_release_groups.by_operator` is 1 on a release group whose album the
-- operator deleted, the only rows the review pass keeps out: the scan also
-- records a group when it removes an album its own adoption added. Every row
-- recorded before the upgrade starts at 0.
--
-- The review pass judges a pending music row again once its last judgement is
-- 7 days old, searching the folder again when its candidates prove nothing.
-- `auto_judged_at` goes to NULL on every pending music row, so the passes after
-- the upgrade judge each of them at once. Every other row is left as it is.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0120)" through its 0120 steps,
-- which drop the table and the column: which artists and albums the operator
-- deleted is lost (every recorded release group is kept), and every review row
-- is kept, its judgement time still cleared.

CREATE TABLE deleted_artists (
    mb_id TEXT NOT NULL PRIMARY KEY
) STRICT;

ALTER TABLE deleted_release_groups
    ADD COLUMN by_operator INTEGER NOT NULL DEFAULT 0 CHECK (by_operator IN (0, 1));

UPDATE scan_review_item
   SET auto_judged_at = NULL
 WHERE media_type = 'music' AND state = 'pending';
