-- An album keeps the genres MusicBrainz votes for and the ones cider gives it.
--
-- `genre_votes` is what MusicBrainz lists for the album's release group, a JSON
-- array of [name, votes], and NULL while it is not known to list any. `genres`
-- is cider's pick, a JSON array of names, the first the most fitting: NULL until
-- it is made, empty when nothing names one. `genres_source` says where the names
-- came from and is NULL without one. `genres_picked_over` is what the pick was
-- made over, the album's files and its votes; the pick is made again once the
-- album holds others.
--
-- No row changes: every album starts without votes and without a pick. The track
-- refresh picks for the albums that hold files, a few hundred a tick, and the
-- weekly read of an artist's albums brings the votes.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0141 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- columns and delete this version; every album is kept. The rest of that file
-- goes on down to v0.50.0. CHANGELOG.md names the version that runs it.

ALTER TABLE albums ADD COLUMN genre_votes TEXT;
ALTER TABLE albums ADD COLUMN genres TEXT;
ALTER TABLE albums ADD COLUMN genres_source TEXT
    CHECK (genres_source IN ('musicbrainz', 'songs', 'artist'));
ALTER TABLE albums ADD COLUMN genres_picked_over TEXT;
