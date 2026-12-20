-- Grabs, blocklist entries and refusals name their title by a foreign key.
--
-- `grab_history`, `download_blocklist` and `grab_refusal` named the movie,
-- series or album they were for by a plain `(target_kind, target_id)` pair no
-- foreign key followed. Title ids are reused (INTEGER PRIMARY KEY without
-- AUTOINCREMENT), so every title delete had to detach the pair by hand, and
-- every write acting on a row read earlier had to check that its title still
-- existed. Each table now carries `movie_id`, `series_id` and `album_id`, each
-- REFERENCES its library table ON DELETE SET NULL, and at most one of them
-- set (a grab from the raw search names none, and a deleted title leaves
-- none). SQLite then detaches a row the moment its title goes, whoever
-- deletes it.
--
-- The columns are added and dropped in place, not rebuilt: `grab_history` is
-- the parent of five tables (the three file tables, `episode_history`,
-- `download_hold`), and inside sqlx's transaction foreign keys stay on, so a
-- rebuild's DROP fails while a file or `episode_history` row links a grab and
-- otherwise deletes every download hold through its cascade (RUNBOOK.md
-- "Rebuilding an FK parent table").
--
-- WHICH VALUES. A pair naming a title that exists moves to that title's
-- column. A pair naming a title no row holds (an insert that raced a delete
-- since 0078) becomes no target; such a grab still open is first retired as
-- failed with the reason 'its library title was deleted', the step a title
-- delete takes, so no loop claims it untargeted. No row is deleted.
--
-- INDEXES. One partial index per new column, so a title's rows and the
-- foreign-key action on a title delete are a search, not a scan; the grab
-- reads keyed by download client and handle, by indexer, by status and by
-- end time get theirs. The `(target_kind, target_id)` index goes with its
-- columns.
--
-- GUARDS. Each guard inserts one boolean into a TEMP table column carrying a
-- CHECK constraint of the guard's name (the 0075 mechanism), so a false guard
-- fails this migration: the transaction rolls back, the database is untouched,
-- and ciderd refuses to start with the guard's name in the error.
--   grab_targets_schema_shape
--       before: each table holds `target_kind` and `target_id` and none of the
--       new columns.
--   grab_targets_rows_kept
--       after: each table holds as many rows as before.
--   grab_targets_pairs_mapped
--       after: each table has a title column set on as many rows as named an
--       existing title before.
--   grab_targets_fk_clean
--       after: no foreign-key violation in the three tables.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 110 from `_sqlx_migrations` and rebuild the three tables with their
-- pair, with foreign keys off (RUNBOOK.md "Soft rollback to v0.50.0"); every
-- row is kept, each title column turning back into its pair.

CREATE TEMP TABLE grab_targets_guard (
    grab_targets_schema_shape INTEGER NOT NULL DEFAULT 1
        CONSTRAINT grab_targets_schema_shape CHECK (grab_targets_schema_shape = 1),
    grab_targets_rows_kept    INTEGER NOT NULL DEFAULT 1
        CONSTRAINT grab_targets_rows_kept CHECK (grab_targets_rows_kept = 1),
    grab_targets_pairs_mapped INTEGER NOT NULL DEFAULT 1
        CONSTRAINT grab_targets_pairs_mapped CHECK (grab_targets_pairs_mapped = 1),
    grab_targets_fk_clean     INTEGER NOT NULL DEFAULT 1
        CONSTRAINT grab_targets_fk_clean CHECK (grab_targets_fk_clean = 1)
) STRICT;

INSERT INTO grab_targets_guard (grab_targets_schema_shape)
SELECT (SELECT count(*) FROM pragma_table_info('grab_history')
         WHERE name IN ('target_kind', 'target_id')) = 2
   AND (SELECT count(*) FROM pragma_table_info('download_blocklist')
         WHERE name IN ('target_kind', 'target_id')) = 2
   AND (SELECT count(*) FROM pragma_table_info('grab_refusal')
         WHERE name IN ('target_kind', 'target_id')) = 2
   AND NOT EXISTS (SELECT 1 FROM pragma_table_info('grab_history')
                    WHERE name IN ('movie_id', 'series_id', 'album_id'))
   AND NOT EXISTS (SELECT 1 FROM pragma_table_info('download_blocklist')
                    WHERE name IN ('movie_id', 'series_id', 'album_id'))
   AND NOT EXISTS (SELECT 1 FROM pragma_table_info('grab_refusal')
                    WHERE name IN ('movie_id', 'series_id', 'album_id'));

CREATE TEMP TABLE grab_targets_pre AS
SELECT 'grab_history' AS tbl,
       (SELECT count(*) FROM grab_history) AS row_count,
       (SELECT count(*) FROM grab_history g
         WHERE (g.target_kind = 'movie' AND EXISTS (SELECT 1 FROM movies WHERE id = g.target_id))
            OR (g.target_kind = 'series' AND EXISTS (SELECT 1 FROM series WHERE id = g.target_id))
            OR (g.target_kind = 'album' AND EXISTS (SELECT 1 FROM albums WHERE id = g.target_id)))
           AS named
UNION ALL
SELECT 'download_blocklist',
       (SELECT count(*) FROM download_blocklist),
       (SELECT count(*) FROM download_blocklist b
         WHERE (b.target_kind = 'movie' AND EXISTS (SELECT 1 FROM movies WHERE id = b.target_id))
            OR (b.target_kind = 'series' AND EXISTS (SELECT 1 FROM series WHERE id = b.target_id))
            OR (b.target_kind = 'album' AND EXISTS (SELECT 1 FROM albums WHERE id = b.target_id)))
UNION ALL
SELECT 'grab_refusal',
       (SELECT count(*) FROM grab_refusal),
       (SELECT count(*) FROM grab_refusal r
         WHERE (r.target_kind = 'movie' AND EXISTS (SELECT 1 FROM movies WHERE id = r.target_id))
            OR (r.target_kind = 'series' AND EXISTS (SELECT 1 FROM series WHERE id = r.target_id))
            OR (r.target_kind = 'album' AND EXISTS (SELECT 1 FROM albums WHERE id = r.target_id)));

UPDATE grab_history
   SET status = 'failed',
       failure_reason = 'its library title was deleted'
 WHERE status = 'grabbed'
   AND target_kind IS NOT NULL
   AND NOT ((target_kind = 'movie' AND EXISTS (SELECT 1 FROM movies WHERE id = grab_history.target_id))
         OR (target_kind = 'series' AND EXISTS (SELECT 1 FROM series WHERE id = grab_history.target_id))
         OR (target_kind = 'album' AND EXISTS (SELECT 1 FROM albums WHERE id = grab_history.target_id)));

ALTER TABLE grab_history ADD COLUMN movie_id INTEGER REFERENCES movies(id) ON DELETE SET NULL;
ALTER TABLE grab_history ADD COLUMN series_id INTEGER REFERENCES series(id) ON DELETE SET NULL;
ALTER TABLE grab_history ADD COLUMN album_id INTEGER REFERENCES albums(id) ON DELETE SET NULL
    CONSTRAINT grab_history_one_target
    CHECK ((movie_id IS NOT NULL) + (series_id IS NOT NULL) + (album_id IS NOT NULL) <= 1);

ALTER TABLE download_blocklist ADD COLUMN movie_id INTEGER REFERENCES movies(id) ON DELETE SET NULL;
ALTER TABLE download_blocklist ADD COLUMN series_id INTEGER REFERENCES series(id) ON DELETE SET NULL;
ALTER TABLE download_blocklist ADD COLUMN album_id INTEGER REFERENCES albums(id) ON DELETE SET NULL
    CONSTRAINT download_blocklist_one_target
    CHECK ((movie_id IS NOT NULL) + (series_id IS NOT NULL) + (album_id IS NOT NULL) <= 1);

ALTER TABLE grab_refusal ADD COLUMN movie_id INTEGER REFERENCES movies(id) ON DELETE SET NULL;
ALTER TABLE grab_refusal ADD COLUMN series_id INTEGER REFERENCES series(id) ON DELETE SET NULL;
ALTER TABLE grab_refusal ADD COLUMN album_id INTEGER REFERENCES albums(id) ON DELETE SET NULL
    CONSTRAINT grab_refusal_one_target
    CHECK ((movie_id IS NOT NULL) + (series_id IS NOT NULL) + (album_id IS NOT NULL) <= 1);

UPDATE grab_history
   SET movie_id = (SELECT id FROM movies WHERE grab_history.target_kind = 'movie' AND id = grab_history.target_id),
       series_id = (SELECT id FROM series WHERE grab_history.target_kind = 'series' AND id = grab_history.target_id),
       album_id = (SELECT id FROM albums WHERE grab_history.target_kind = 'album' AND id = grab_history.target_id)
 WHERE target_kind IS NOT NULL;

UPDATE download_blocklist
   SET movie_id = (SELECT id FROM movies WHERE download_blocklist.target_kind = 'movie' AND id = download_blocklist.target_id),
       series_id = (SELECT id FROM series WHERE download_blocklist.target_kind = 'series' AND id = download_blocklist.target_id),
       album_id = (SELECT id FROM albums WHERE download_blocklist.target_kind = 'album' AND id = download_blocklist.target_id)
 WHERE target_kind IS NOT NULL;

UPDATE grab_refusal
   SET movie_id = (SELECT id FROM movies WHERE grab_refusal.target_kind = 'movie' AND id = grab_refusal.target_id),
       series_id = (SELECT id FROM series WHERE grab_refusal.target_kind = 'series' AND id = grab_refusal.target_id),
       album_id = (SELECT id FROM albums WHERE grab_refusal.target_kind = 'album' AND id = grab_refusal.target_id)
 WHERE target_kind IS NOT NULL;

DROP INDEX idx_grab_history_target;
ALTER TABLE grab_history DROP COLUMN target_kind;
ALTER TABLE grab_history DROP COLUMN target_id;
ALTER TABLE download_blocklist DROP COLUMN target_kind;
ALTER TABLE download_blocklist DROP COLUMN target_id;
ALTER TABLE grab_refusal DROP COLUMN target_kind;
ALTER TABLE grab_refusal DROP COLUMN target_id;

CREATE INDEX idx_grab_history_movie ON grab_history (movie_id) WHERE movie_id IS NOT NULL;
CREATE INDEX idx_grab_history_series ON grab_history (series_id) WHERE series_id IS NOT NULL;
CREATE INDEX idx_grab_history_album ON grab_history (album_id) WHERE album_id IS NOT NULL;
CREATE INDEX idx_grab_history_client_handle ON grab_history (external_id, download_client);
CREATE INDEX idx_grab_history_indexer ON grab_history (indexer_id) WHERE indexer_id IS NOT NULL;
CREATE INDEX idx_grab_history_status ON grab_history (status);
CREATE INDEX idx_grab_history_finished ON grab_history (finished_at) WHERE finished_at IS NOT NULL;
CREATE INDEX idx_download_blocklist_movie ON download_blocklist (movie_id) WHERE movie_id IS NOT NULL;
CREATE INDEX idx_download_blocklist_series ON download_blocklist (series_id) WHERE series_id IS NOT NULL;
CREATE INDEX idx_download_blocklist_album ON download_blocklist (album_id) WHERE album_id IS NOT NULL;
CREATE INDEX idx_grab_refusal_movie ON grab_refusal (movie_id) WHERE movie_id IS NOT NULL;
CREATE INDEX idx_grab_refusal_series ON grab_refusal (series_id) WHERE series_id IS NOT NULL;
CREATE INDEX idx_grab_refusal_album ON grab_refusal (album_id) WHERE album_id IS NOT NULL;

INSERT INTO grab_targets_guard (grab_targets_rows_kept)
SELECT (SELECT count(*) FROM grab_history)
           = (SELECT row_count FROM grab_targets_pre WHERE tbl = 'grab_history')
   AND (SELECT count(*) FROM download_blocklist)
           = (SELECT row_count FROM grab_targets_pre WHERE tbl = 'download_blocklist')
   AND (SELECT count(*) FROM grab_refusal)
           = (SELECT row_count FROM grab_targets_pre WHERE tbl = 'grab_refusal');

INSERT INTO grab_targets_guard (grab_targets_pairs_mapped)
SELECT (SELECT count(*) FROM grab_history
         WHERE movie_id IS NOT NULL OR series_id IS NOT NULL OR album_id IS NOT NULL)
           = (SELECT named FROM grab_targets_pre WHERE tbl = 'grab_history')
   AND (SELECT count(*) FROM download_blocklist
         WHERE movie_id IS NOT NULL OR series_id IS NOT NULL OR album_id IS NOT NULL)
           = (SELECT named FROM grab_targets_pre WHERE tbl = 'download_blocklist')
   AND (SELECT count(*) FROM grab_refusal
         WHERE movie_id IS NOT NULL OR series_id IS NOT NULL OR album_id IS NOT NULL)
           = (SELECT named FROM grab_targets_pre WHERE tbl = 'grab_refusal');

INSERT INTO grab_targets_guard (grab_targets_fk_clean)
SELECT NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('grab_history'))
   AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('download_blocklist'))
   AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check('grab_refusal'));

DROP TABLE grab_targets_pre;
DROP TABLE grab_targets_guard;
