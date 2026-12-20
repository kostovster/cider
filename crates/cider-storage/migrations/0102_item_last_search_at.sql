-- Each episode and album records when the automatic search last searched it.
--
-- The loops re-searched a series or an artist as a whole every
-- `rss_min_recheck_secs`. An item missing for 30 days or more is now searched
-- once a day, and the loop gates each item on its own stamp: an episode, a
-- season pack through each episode it covers, an album. The series and artist
-- `last_search_at` stay; they order the walk and keep the re-search interval
-- between two visits of one title. A movie already has its own stamp.
--
-- Each new stamp starts at its series' or artist's stamp, the last time the
-- loop could have searched the item, so the upgrade searches nothing early.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 102 from `_sqlx_migrations` and drop both columns in one transaction
-- (RUNBOOK.md "Soft rollback to v0.50.0 (0100, 0101, 0102)"); every row is
-- kept.

ALTER TABLE episodes ADD COLUMN last_search_at INTEGER;
ALTER TABLE albums ADD COLUMN last_search_at INTEGER;

UPDATE episodes
   SET last_search_at = (SELECT series.last_search_at FROM series
                          WHERE series.id = episodes.series_id);
UPDATE albums
   SET last_search_at = (SELECT artists.last_search_at FROM artists
                          WHERE artists.id = albums.artist_id);
