-- An album no longer stops its automatic search after failed grabs: it
-- keeps searching, damped by the failure backoff alone. The two facts
-- migration 0097 added for the stop go.
--
-- `albums.search_resumed_at` was when the operator last resumed a stopped
-- album; nothing resumes one now. Its failures count from its last import
-- again, so an album resumed earlier backs off by every failure since that
-- import, at most 48 hours after the newest.
--
-- `track_history.setup_failure` marked the failures that backed an album off
-- without counting toward its stop; every failure now only backs it off.
--
-- ALBUM TRIGGERS: dropping a column rewrites no trigger, so the two
-- `activity_event` triggers on `albums` stay as they are.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0113)" through its 0113 steps,
-- which delete this version and add both columns back in their old places;
-- every row is kept.

ALTER TABLE albums DROP COLUMN search_resumed_at;

ALTER TABLE track_history DROP COLUMN setup_failure;
