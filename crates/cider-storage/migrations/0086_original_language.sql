-- The original language of every movie and series (ADR 0037 §2.5, #715).
--
-- `movies.original_language` and `series.original_language` hold the title's
-- TMDB `original_language` as a lowercase ISO 639-1 code: the
-- `cider_core::LanguageCode` storage-contract string, with no CHECK. NULL
-- means unknown. A value the repo cannot decode is `MalformedData`.
--
-- Every existing title starts unknown. The add and every metadata refresh
-- that already writes the row fill it in; a refresh whose provider supplies
-- none keeps the stored value.
--
-- The 0082 `activity_event` triggers on `movies` survive the ALTER TABLE: the
-- column is added and dropped in place, never by a table rebuild.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 86 from `_sqlx_migrations` and drop both columns, in one
-- transaction; every title is kept. RUNBOOK.md "Soft rollback to v0.40.0
-- (0085, 0086)".

ALTER TABLE movies ADD COLUMN original_language TEXT;

ALTER TABLE series ADD COLUMN original_language TEXT;
