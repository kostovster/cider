-- Each grab stores who chose its release: the operator from a release list, or
-- cider's own search; and, for a pick from an episode's list, which episode.
--
-- `picked_by_hand` is 1 for a grab made from the release list of a movie, a
-- series, a season, an episode or an album. `picked_episode_id` names the
-- episode whose list it was, and is empty for every other list and once the
-- episode is gone. A movie or an episode picked so replaces the older files it
-- holds whatever their quality, while a copy cider chose replaces them only
-- when the profile ranks it higher. Nothing recorded before says who chose a
-- release, so every grab stored by then reads 0 and is imported by the rule it
-- was grabbed under, one still downloading included.
--
-- ROLLBACK: an older image does not read these columns. Restore the pre-upgrade
-- snapshot, or, with ciderd stopped, run only the 0132 steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which drop the columns and delete
-- this version; every grab is kept. The rest of that file goes on down to
-- v0.50.0. CHANGELOG.md names the version that runs it.

ALTER TABLE grab_history
    ADD COLUMN picked_by_hand INTEGER NOT NULL DEFAULT 0
        CHECK (picked_by_hand IN (0, 1));

ALTER TABLE grab_history
    ADD COLUMN picked_episode_id INTEGER REFERENCES episodes(id) ON DELETE SET NULL
        CHECK (picked_episode_id IS NULL OR picked_by_hand = 1);

CREATE INDEX idx_grab_history_picked_episode
    ON grab_history (picked_episode_id) WHERE picked_episode_id IS NOT NULL;
