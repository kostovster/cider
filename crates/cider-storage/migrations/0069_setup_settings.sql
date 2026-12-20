-- First-run onboarding wizard completion (#573, epic #572). The per-prerequisite
-- progress the wizard branches on is computed live from the tables it already
-- queries (root folders, download clients, indexers, metadata providers, the
-- library) and is NOT persisted. What persists is a single one-way completion
-- latch: once the operator finishes or dismisses the wizard, `completed_at` is
-- stamped and never cleared, so a later emptied library cannot resurrect the
-- wizard. The dashboard's own empty-state predicate stays live and independent.
--
-- `setup_settings` is a singleton row (`CHECK (id = 1)`, the `download_settings`
-- pattern) seeded with `completed_at` NULL (wizard never completed). All
-- timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS setup_settings (
    id           INTEGER PRIMARY KEY CHECK (id = 1),
    completed_at INTEGER
) STRICT;

INSERT INTO setup_settings (id) VALUES (1);
