-- Each indexer's search outcomes: one row per indexer a search fan-out
-- dialled, written when the search ends, with how the indexer answered and how
-- long it took.
--
-- `outcome` is `answered` (releases or none), `timed_out`, `rate_limited` or
-- `failed`. The writer deletes an indexer's rows older than 30 days whenever it
-- records that indexer again, and a deleted indexer's rows go with it.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.49.0 (0098, 0099)", which deletes this
-- version and drops the table.

CREATE TABLE indexer_search_outcome (
    id          INTEGER PRIMARY KEY,
    indexer_id  INTEGER NOT NULL REFERENCES indexers(id) ON DELETE CASCADE,
    searched_at INTEGER NOT NULL,
    outcome     TEXT    NOT NULL
        CHECK (outcome IN ('answered', 'timed_out', 'rate_limited', 'failed')),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0)
) STRICT;

CREATE INDEX idx_indexer_search_outcome_indexer
    ON indexer_search_outcome (indexer_id, searched_at);
