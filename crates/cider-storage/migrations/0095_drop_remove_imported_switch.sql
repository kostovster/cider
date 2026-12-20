-- A download cider grabbed for a library title now leaves its download client
-- once fully imported, with no setting read, so the operator's switch for it
-- goes. The unmonitor-at-cutoff switch and the row's write time stay.
--
-- `DROP COLUMN` is STRICT-safe here: no index, FK, PK, generated column or
-- CHECK names `remove_imported_from_client`, so the table needs no rebuild.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.48.2 (0088)", which deletes this version and
-- rebuilds the table with the column back in its place, off.

ALTER TABLE download_settings DROP COLUMN remove_imported_from_client;
