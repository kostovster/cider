-- The release language a quality profile admits (ADR 0037 §2.3, #715).
--
-- `quality_profiles.language` is `any` or the ISO 639-1 code of one language
-- of the parser's vocabulary: the `cider_core::ProfileLanguage` storage-contract
-- string, stored like `media_type` with no CHECK, so adding a language is a
-- Rust enum change. A value the repo cannot decode is `MalformedData`.
--
-- Every existing profile admits any language. The seeded "HD English" video
-- profiles (ids 1 and 2, migrations 0011 and 0024) are set to English; the
-- `media_type` guard keeps a music profile `any` even on a hand-edited install.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 85 from `_sqlx_migrations` and drop the column, in one transaction;
-- every other profile setting is kept. RUNBOOK.md "Soft rollback to v0.40.0
-- (0085)".

ALTER TABLE quality_profiles ADD COLUMN language TEXT NOT NULL DEFAULT 'any';

UPDATE quality_profiles SET language = 'en' WHERE id IN (1, 2) AND media_type IN ('movies', 'tv');
