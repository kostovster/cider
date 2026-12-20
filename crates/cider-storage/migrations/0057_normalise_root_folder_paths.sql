-- Normalise `root_folders.path` and merge the duplicates the byte-exact UNIQUE
-- constraint let through (#416).
--
-- `/music/` and `/music` name one directory, but `path TEXT NOT NULL UNIQUE`
-- compares bytes, so both stored and the operator saw Music listed twice.
--
-- Which spelling survives is NOT decidable from the text: in the field the
-- trailing-slash row is the referenced one for tv and movies (`/tv/`, `/movies/`)
-- while the bare row is the referenced one for music (`/music`). So the survivor
-- is chosen by data, not by spelling — prefer the row already storing the
-- normalised form, else the lowest id — and every foreign key pointing at a
-- loser is repointed at the survivor before the loser is deleted.
--
-- `rtrim(path, '/')` strips every trailing separator; a path that is all
-- separators (`/`, `//`) normalises back to a bare `/`.

CREATE TEMP TABLE rf_norm AS
SELECT
    id,
    path,
    CASE WHEN rtrim(path, '/') = '' THEN '/' ELSE rtrim(path, '/') END AS norm
FROM root_folders;

-- One survivor per normalised path.
CREATE TEMP TABLE rf_survivor AS
SELECT
    n.norm AS norm,
    COALESCE(
        (SELECT s.id FROM rf_norm s
          WHERE s.norm = n.norm AND s.path = s.norm
          ORDER BY s.id LIMIT 1),
        (SELECT MIN(m.id) FROM rf_norm m WHERE m.norm = n.norm)
    ) AS survivor_id
FROM rf_norm n
GROUP BY n.norm;

-- Every row that is not its normalised path's survivor.
CREATE TEMP TABLE rf_loser AS
SELECT n.id AS loser_id, s.survivor_id AS survivor_id
FROM rf_norm n
JOIN rf_survivor s ON s.norm = n.norm
WHERE n.id <> s.survivor_id;

-- Repoint the three foreign keys onto the survivor.
UPDATE movies
   SET root_folder_id = (SELECT l.survivor_id FROM rf_loser l WHERE l.loser_id = movies.root_folder_id)
 WHERE root_folder_id IN (SELECT loser_id FROM rf_loser);

UPDATE series
   SET root_folder_id = (SELECT l.survivor_id FROM rf_loser l WHERE l.loser_id = series.root_folder_id)
 WHERE root_folder_id IN (SELECT loser_id FROM rf_loser);

UPDATE artists
   SET root_folder_id = (SELECT l.survivor_id FROM rf_loser l WHERE l.loser_id = artists.root_folder_id)
 WHERE root_folder_id IN (SELECT loser_id FROM rf_loser);

-- Drop the merged-away rows, then normalise what remains. Deleting first keeps
-- the UNIQUE index satisfied at every step of the rewrite.
DELETE FROM root_folders WHERE id IN (SELECT loser_id FROM rf_loser);

UPDATE root_folders
   SET path = (SELECT n.norm FROM rf_norm n WHERE n.id = root_folders.id)
 WHERE path <> (SELECT n.norm FROM rf_norm n WHERE n.id = root_folders.id);

DROP TABLE rf_loser;
DROP TABLE rf_survivor;
DROP TABLE rf_norm;
