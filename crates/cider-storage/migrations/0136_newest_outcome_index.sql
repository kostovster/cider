-- The recorded search outcomes gain an index by indexer and id.
--
-- An indexer's failed searches in a row are the outcomes recorded after the
-- newest one that ends the row. With this index that one is found at once and
-- only what came after it is read; the index over (indexer_id, searched_at)
-- does not know the order they were recorded in, so the whole table was read
-- instead. No row changes.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0136 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- index and delete this version; every outcome is kept. The rest of that file
-- goes on down to v0.50.0. CHANGELOG.md names the version that runs it.

CREATE INDEX idx_indexer_search_outcome_newest
    ON indexer_search_outcome (indexer_id, id);
