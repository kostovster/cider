-- An album records whether its artist's discography, as MusicBrainz's own
-- artist page shows it (`release-group-status=website-default`), leaves its
-- release group out.
--
-- `left_out_of_discography` is 1 on an album whose release group that view
-- did not list at the artist's last discography re-check, for whatever reason
-- (a group whose releases are only bootleg, promotional, pseudo- or cancelled
-- releases, one merged away or credited elsewhere), and 0 on one it listed.
-- The re-check writes it for every album of the artist it read; an artist's
-- switch never monitors an album marked 1, nor does a lost file. Every
-- stored album starts at 0.
--
-- Every artist's `discography_checked_at` is cleared, so each is re-checked,
-- and its albums marked, within about a day of the upgrade instead of up to a
-- week; until then an artist's switch would monitor its left-out albums
-- again. Two reads take the stamp: `ArtistRepo::discography_due`, which
-- serves unstamped artists first by id, so an artist added meanwhile waits
-- its turn for those hours; and the track refresh's candidates
-- (`AlbumRepo::track_refresh_candidates`), which retry a track-less album
-- MusicBrainz did not know only once its artist's stamp is newer than the
-- album's, so those retries wait until each artist is stamped again.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0128)" through its 0128
-- steps, which drop the column, then delete this version; every album is
-- kept, and the cleared stamps stay cleared.

ALTER TABLE albums
    ADD COLUMN left_out_of_discography INTEGER NOT NULL DEFAULT 0
        CHECK (left_out_of_discography IN (0, 1));

UPDATE artists SET discography_checked_at = NULL;
