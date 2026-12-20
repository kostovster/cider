-- Snapshot the request target's display metadata onto the row (Phase 7 / Seerr
-- replacement, request-portal UI).
--
-- A request listing renders a card (title, year, poster) without a per-row
-- metadata lookup by reading these columns, captured once at create time from
-- the metadata provider. `target_title` is required (an existing target always
-- has one); the `NOT NULL DEFAULT ''` covers any rows written before this
-- migration. `target_year` / `target_poster_url` are best-effort and nullable.

ALTER TABLE requests ADD COLUMN target_title TEXT NOT NULL DEFAULT '';
ALTER TABLE requests ADD COLUMN target_year INTEGER;
ALTER TABLE requests ADD COLUMN target_poster_url TEXT;
