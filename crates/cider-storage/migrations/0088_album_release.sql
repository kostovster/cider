-- An album records which release of its release group its tracklist came from.
--
-- An album stored only the tracklist of the release group's standard edition,
-- so a library-scan folder holding another edition (a reissue, a deluxe disc 2,
-- a bonus track) had no slot for its files and could not be adopted. The scan
-- now fills a track-less album from the edition that holds the folder's files
-- and records that release here, so the track refresh reads the same release
-- again if the album is ever refreshed.
--
-- `albums.release_mb_id` is NULL for an album whose tracklist is the release
-- group's standard edition (every album when this migration runs, and every
-- album the track refresh populates), else the MusicBrainz release id the scan
-- populated it from.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 88 from `_sqlx_migrations` and drop the column, in one transaction
-- (RUNBOOK.md "Soft rollback to v0.48.2 (0088)"); every album and track is
-- kept, and an album filled from another edition keeps that edition's tracks.

ALTER TABLE albums ADD COLUMN release_mb_id TEXT;
