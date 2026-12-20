-- A track that is not on its album's standard edition can be optional.
--
-- Many stored tracklists are a superset edition (deluxe, 2CD, bonus tracks)
-- that the Lidarr migration picked, while the downloads that exist are the
-- standard edition, so such an album stayed missing and was re-grabbed forever.
-- The track refresh now compares each monitored album's tracks with the
-- tracklist of the release MusicBrainz lists for its release group, once per
-- album, and marks every track that has no file and is on no listed position
-- (by recording id, or by title) as optional. Nothing is added, moved or
-- deleted, and a track with a file is never marked.
--
-- `tracks.edition_extra` is NULL for a track the comparison left alone (every
-- track that exists when this migration runs), 'optional' for a track the
-- comparison marked (it no longer makes its album missing and is never
-- searched for), and 'wanted' for a marked track the operator asked for again
-- (the comparison never marks it again).
--
-- `albums.edition_judged_at` (Unix seconds) stamps an album the comparison is
-- done with; NULL (every album when this migration runs) leaves it for the
-- track refresh to reach.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 80 from `_sqlx_migrations` and drop the two columns, in one
-- transaction; every row is kept and every optional track is wanted again.
-- RUNBOOK.md "Track identity rebuild (0075): soft rollback keeps the data" runs
-- these steps first: 0075's re-run refuses a `tracks` table with this column.

ALTER TABLE tracks ADD COLUMN edition_extra TEXT
    CHECK (edition_extra IN ('optional', 'wanted'));
ALTER TABLE albums ADD COLUMN edition_judged_at INTEGER;
