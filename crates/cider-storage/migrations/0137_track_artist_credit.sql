-- A track stores the artists MusicBrainz credits it to.
--
-- `artist_credit` is the credit as MusicBrainz writes it ("Artist A feat.
-- Artist B"), and NULL where it is not known; an empty text is refused. A
-- compilation's file names take a song's artist from it.
--
-- No row changes: every stored track starts without its credit. The track
-- refresh then reads those of the compilations that hold files, a few albums a
-- tick; a tracklist read from here on stores the credits of the tracks it
-- writes, not of every track it lists.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0137 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- column and delete this version; every track is kept. The rest of that file
-- goes on down to v0.50.0. CHANGELOG.md names the version that runs it.

ALTER TABLE tracks ADD COLUMN artist_credit TEXT CHECK (artist_credit <> '');
