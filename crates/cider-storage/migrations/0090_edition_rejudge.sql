-- The track refresh compares each album with its standard edition again where
-- the comparison may now mark another track optional.
--
-- The comparison kept every stored track whose title the standard edition
-- lists, so a bonus-disc track repeating a standard song under another
-- recording stayed wanted and its album never completed on a standard
-- download. It now gives each listed position to one stored track at most (a
-- recording first, then a title, over the positions left), so it can only mark
-- more tracks, never fewer. That needs a file-less, unmarked track and a second
-- unmarked track on the same album to compete for one position: an album with
-- neither can come out no differently. A track the comparison marked or the
-- operator wanted again was on no listed position, so it competes for none.
-- An album filled from another edition (`release_mb_id` set) was compared one
-- position at a time already.
--
-- This clears `albums.edition_judged_at` on every other compared album, so the
-- track refresh compares it once more as it reaches it (a monitored album now,
-- an unmonitored one once it is monitored). The comparison never marks a filed
-- track or one the operator wanted again, and no mark is cleared here.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 90 from `_sqlx_migrations` (RUNBOOK.md "Soft rollback to v0.48.2
-- (0088)"); every row is kept, and an album not compared again yet is compared
-- by the older rule, which marks no track this one would not.

UPDATE albums
   SET edition_judged_at = NULL
 WHERE edition_judged_at IS NOT NULL
   AND release_mb_id IS NULL
   AND EXISTS (
       SELECT 1
         FROM tracks AS track
        WHERE track.album_id = albums.id
          AND track.edition_extra IS NULL
          AND NOT EXISTS (SELECT 1 FROM track_files AS file WHERE file.track_id = track.id)
          AND EXISTS (
              SELECT 1
                FROM tracks AS rival
               WHERE rival.album_id = track.album_id
                 AND rival.id <> track.id
                 AND rival.edition_extra IS NULL
          )
   );
