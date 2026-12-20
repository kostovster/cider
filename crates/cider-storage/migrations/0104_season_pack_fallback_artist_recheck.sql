-- A season counts its empty automatic searches, an artist records when its
-- discography was last checked, and the release groups of deleted albums are
-- remembered per artist.
--
-- `seasons.empty_search_cycles` counts the automatic search passes in which
-- every searched episode of the season found nothing; a grab for any of its
-- episodes sets it back to 0, and a pass that errored neither counts nor resets
-- it. From 2, a partly filed season whose episodes
-- have all aired is searched as one season pack. Every season starts at 0.
--
-- `artists.discography_checked_at` is when the weekly re-check last read the
-- artist's release groups from MusicBrainz. Only a followed artist (one with a
-- monitored album) is re-checked. NULL means never: every followed artist is
-- due once after the upgrade, a few per track-population tick.
--
-- `deleted_release_groups` holds the release group of each album deleted from
-- the library, for its artist, so the weekly re-check never adds it back. An
-- artist delete drops its rows. It starts empty.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 104 from `_sqlx_migrations`, drop the table and both columns in one
-- transaction (RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0104)"); every
-- season and artist row is kept, the deleted release groups are lost.

ALTER TABLE seasons ADD COLUMN empty_search_cycles INTEGER NOT NULL DEFAULT 0;
ALTER TABLE artists ADD COLUMN discography_checked_at INTEGER;

CREATE TABLE deleted_release_groups (
    artist_id INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE,
    mb_id     TEXT    NOT NULL,
    PRIMARY KEY (artist_id, mb_id)
) STRICT;
