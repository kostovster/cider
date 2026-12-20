-- Cleanup gives each `deleted` episode-history row it writes the note
-- "removed after watching", so the series page can say an episode's file went
-- after it was watched; the operator's own file delete writes no note. Before
-- this release cleanup wrote none either. Cleanup unmonitors every episode it
-- removes a file of, and the operator's file delete leaves the episode
-- monitored, so a `deleted` row with no release title on an episode that is
-- unmonitored now is taken as cleanup's and gets the note. A file the operator
-- deleted from an episode later unmonitored by hand reads as removed after
-- watching too.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 106 from `_sqlx_migrations` (RUNBOOK.md "Soft rollback to v0.50.0
-- (0100 to 0106)"); the notes stay, and the older image shows them as the
-- rows' release title.

UPDATE episode_history
   SET release_title = 'removed after watching'
 WHERE kind = 'deleted'
   AND release_title IS NULL
   AND episode_id IN (SELECT id FROM episodes WHERE monitored = 0);
