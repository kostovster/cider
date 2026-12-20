-- TMDB is the only TV metadata provider, so the stored TVDB API key has no
-- reader. Its column goes with it rather than keeping an encrypted secret at
-- rest that nothing uses; the TMDB key, the region and the MusicBrainz
-- User-Agent stay as they are.
--
-- `DROP COLUMN` is STRICT-safe here: no index, FK, PK, generated column or
-- CHECK names `tvdb_api_key_enc`, so the table needs no rebuild.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.48.2 (0088)", which deletes this version and
-- rebuilds the table with the column back in its place, empty; only the
-- snapshot keeps a TVDB key stored before the upgrade.

ALTER TABLE metadata_settings DROP COLUMN tvdb_api_key_enc;
