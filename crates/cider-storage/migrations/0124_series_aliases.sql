-- A series carries the extra release names the operator gives it.
--
-- Each row is one alias of its series: a whole title of 1 to 512 bytes and,
-- when set, the year a release may write beside it. The aliases go with their
-- series when it is deleted. No series has an alias at the upgrade.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0124)" through its 0124
-- steps, which delete this version and drop the table; every series is kept
-- and its aliases are lost.

CREATE TABLE series_aliases (
    id INTEGER PRIMARY KEY,
    series_id INTEGER NOT NULL REFERENCES series (id) ON DELETE CASCADE,
    title TEXT NOT NULL CHECK (length(CAST(title AS BLOB)) BETWEEN 1 AND 512),
    year INTEGER CHECK (year IS NULL OR year BETWEEN 1000 AND 9999)
) STRICT;

CREATE INDEX idx_series_aliases_series ON series_aliases (series_id);
