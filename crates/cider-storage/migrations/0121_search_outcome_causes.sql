-- Each recorded indexer outcome says why a failed dial failed, whether a cache
-- answered, and what dialled it.
--
-- `outcome` gains `cut` (the caller's budget, or the dial's wait for its turn
-- at cider's own queue, ran out first: never the indexer's fault),
-- `challenged` (a bot challenge answered in the indexer's place),
-- `auth_refused`, `unreachable` and `malformed`; `failed` keeps every other
-- failure. `cache` is `hit` when a cache answered in the origin's place,
-- `miss` when the origin answered, NULL when the answer did not say. `via` is
-- `search` for a search's dial and `probe` for a health probe's.
--
-- The `outcome` CHECK lists the kinds, so the table is rebuilt. Every outcome
-- keeps its id and columns and is a `search`, with no cache status: the
-- outcomes recorded before this were all searches, a benched indexer's
-- passing test search included.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0121)" through its 0121 steps,
-- which delete this version, every probe's outcome and every cut search,
-- record each typed failure as `failed` and rebuild the table with the 0099
-- `outcome` CHECK and without `via` and `cache`; every other outcome is kept.

CREATE TABLE indexer_search_outcome_rebuilt (
    id          INTEGER PRIMARY KEY,
    indexer_id  INTEGER NOT NULL REFERENCES indexers(id) ON DELETE CASCADE,
    searched_at INTEGER NOT NULL,
    outcome     TEXT    NOT NULL
        CHECK (outcome IN ('answered', 'cut', 'rate_limited', 'timed_out', 'challenged',
                           'auth_refused', 'unreachable', 'malformed', 'failed')),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    via         TEXT    NOT NULL CHECK (via IN ('search', 'probe')),
    cache       TEXT             CHECK (cache IN ('hit', 'miss'))
) STRICT;

INSERT INTO indexer_search_outcome_rebuilt
    (id, indexer_id, searched_at, outcome, duration_ms, via, cache)
SELECT id, indexer_id, searched_at, outcome, duration_ms, 'search', NULL
  FROM indexer_search_outcome;

DROP TABLE indexer_search_outcome;

ALTER TABLE indexer_search_outcome_rebuilt RENAME TO indexer_search_outcome;

CREATE INDEX idx_indexer_search_outcome_indexer
    ON indexer_search_outcome (indexer_id, searched_at);
