-- An indexer whose site answers with a rate limit is slowed down, not stored
-- unhealthy: `throttled_since` is when its run of rate limits began and
-- `throttled_until` until when the default searches leave it out. Both are
-- set together or both NULL; an answered search or a passing probe clears
-- them. `last_passed_test_at` is when an operator's Test of the indexer last
-- passed: Home counts only the failed searches after it. Every indexer starts
-- with none of them.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0115)" through its 0115 steps,
-- which delete this version and drop the three columns; every indexer is kept.

ALTER TABLE indexers ADD COLUMN throttled_since INTEGER;
ALTER TABLE indexers ADD COLUMN throttled_until INTEGER
    CHECK ((throttled_until IS NULL) = (throttled_since IS NULL));
ALTER TABLE indexers ADD COLUMN last_passed_test_at INTEGER;
