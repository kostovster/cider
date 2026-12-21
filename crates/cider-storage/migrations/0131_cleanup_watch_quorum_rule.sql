-- The watched-media cleanup stores the operator's rule for how many of the
-- ticked accounts must have watched an item before it is deleted.
--
-- `watch_quorum_rule` is `half` (at least half of the ticked accounts, rounded
-- up, never fewer than two unless only one is ticked: the rule cider always
-- applied) or `any_two` (any two of them, or the one when only one is
-- ticked). The number itself is still never stored: cider derives it from the
-- rule and the accounts at each run and serves it as `watch_quorum`. Every
-- stored policy reads `half` after this migration, so nothing deletes more
-- until the operator chooses any two in Settings.
--
-- ROLLBACK: an older image does not read this column. Restore the pre-upgrade
-- snapshot, or, with ciderd stopped, run only the 0131 steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which drop the column and delete
-- this version; the rest of the policy is kept, and the rule chosen is lost.
-- The rest of that file goes on down to v0.50.0. CHANGELOG.md names the
-- version that runs it.

ALTER TABLE cleanup_settings
    ADD COLUMN watch_quorum_rule TEXT NOT NULL DEFAULT 'half'
        CHECK (watch_quorum_rule IN ('half', 'any_two'));
