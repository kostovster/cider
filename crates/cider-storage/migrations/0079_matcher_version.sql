-- A music verdict records the track matcher that reached it.
--
-- `grab_history.matcher_version` is the `cider_import::music::MATCHER_VERSION`
-- under which the music import loop judged the grab: stamped when it imports the
-- grab and when it retires a download that made no import progress (zero
-- progress, or every file refused by track matching). The music search skips a
-- release an album already has a verdict on under the current matcher, so the
-- same release is not downloaded again for the same outcome; a newer matcher
-- judges it afresh. NULL means no matcher verdict: every row that exists when
-- this migration runs (no version was recorded, so each reads as older than any
-- matcher), and every grab a matcher never judged (open, stalled, errored,
-- vanished, source gone, movie and series grabs).
--
-- `download_blocklist.matcher_version` is set only on an entry the music loop
-- wrote because every file of the release was refused by track matching. Such
-- an entry is a verdict of the matcher, not of the release, so ciderd deletes it
-- at startup once the running matcher is newer. Every other entry stays NULL and
-- never expires. The backfill stamps the unmatched entries that exist now with
-- 0, older than any matcher, so a release a matcher bug blocklisted before this
-- column existed is grabbable again after the upgrade. They are found by the
-- reason the music loop has written for them since #734; nothing else writes
-- that text.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 79 from `_sqlx_migrations` and drop the two columns, in one
-- transaction; every row is kept. Unmatched entries the new binary expired stay
-- deleted. RUNBOOK.md "Track identity rebuild (0075): soft rollback keeps the
-- data" runs these steps first.

ALTER TABLE grab_history ADD COLUMN matcher_version INTEGER;
ALTER TABLE download_blocklist ADD COLUMN matcher_version INTEGER;

UPDATE download_blocklist
SET matcher_version = 0
WHERE reason = 'completed download matched no track of its album';
