-- Each grab records the id of the indexer it came from, beside the label it
-- already kept, so an indexer's imported grabs are counted by its row and a
-- rename never loses them.
--
-- A grab names its indexer by label only, and the label is the indexer's name
-- at grab time. The id is the indexer whose name equals that label when exactly
-- one indexer carries the name, else NULL: a grab with no label, one whose
-- indexer is gone, or one whose label two indexers share. Deleting an indexer
-- clears the id on its grabs.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 107 from `_sqlx_migrations` and drop the column in one transaction
-- (RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0108)"); every grab is kept.

ALTER TABLE grab_history ADD COLUMN indexer_id INTEGER REFERENCES indexers(id) ON DELETE SET NULL;

UPDATE grab_history
   SET indexer_id = (SELECT MIN(i.id) FROM indexers i
                      WHERE i.name = grab_history.indexer
                     HAVING COUNT(*) = 1)
 WHERE indexer IS NOT NULL;
