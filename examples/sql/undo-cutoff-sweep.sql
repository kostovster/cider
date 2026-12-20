-- Monitors again what one "Apply now" unmonitored (Settings, Downloading, After
-- download: "Stop searching once upgrades are done"). An item changed since, by
-- hand or by an import, stays as it is.
--
-- Below, data/cider.db stands for your database file. cider can keep running.
--
-- 1. Copy the database:
--      sqlite3 data/cider.db ".backup 'data/cider.db.pre-undo'"
-- 2. Find the sweep's id (its id, when it ran, how many items it unmonitored):
--      sqlite3 data/cider.db "SELECT detail ->> 'sweep_id', datetime(min(at), 'unixepoch'), count(*) FROM activity_event WHERE reason = 'cutoff_sweep' GROUP BY 1 ORDER BY 2"
-- 3. Run it with that id in place of 0123456789abcdef:
--      sed 's/<sweep-id>/0123456789abcdef/' examples/sql/undo-cutoff-sweep.sql | sqlite3 -bail data/cider.db
BEGIN;
UPDATE movies SET monitored = 1 WHERE id IN (SELECT e.subject_id FROM activity_event e WHERE e.subject_kind = 'movie' AND e.reason = 'cutoff_sweep' AND e.detail ->> 'sweep_id' = '<sweep-id>' AND e.id = (SELECT max(n.id) FROM activity_event n WHERE n.subject_kind = e.subject_kind AND n.subject_id = e.subject_id AND n.kind IN ('auto_unmonitored', 'remonitored')));
UPDATE episodes SET monitored = 1 WHERE id IN (SELECT e.subject_id FROM activity_event e WHERE e.subject_kind = 'episode' AND e.reason = 'cutoff_sweep' AND e.detail ->> 'sweep_id' = '<sweep-id>' AND e.id = (SELECT max(n.id) FROM activity_event n WHERE n.subject_kind = e.subject_kind AND n.subject_id = e.subject_id AND n.kind IN ('auto_unmonitored', 'remonitored')));
UPDATE seasons SET monitored = 1 WHERE id IN (SELECT e.subject_id FROM activity_event e WHERE e.subject_kind = 'season' AND e.reason = 'cutoff_sweep' AND e.detail ->> 'sweep_id' = '<sweep-id>' AND e.id = (SELECT max(n.id) FROM activity_event n WHERE n.subject_kind = e.subject_kind AND n.subject_id = e.subject_id AND n.kind IN ('auto_unmonitored', 'remonitored')));
UPDATE albums SET monitored = 1 WHERE id IN (SELECT e.subject_id FROM activity_event e WHERE e.subject_kind = 'album' AND e.reason = 'cutoff_sweep' AND e.detail ->> 'sweep_id' = '<sweep-id>' AND e.id = (SELECT max(n.id) FROM activity_event n WHERE n.subject_kind = e.subject_kind AND n.subject_id = e.subject_id AND n.kind IN ('auto_unmonitored', 'remonitored')));
COMMIT;
