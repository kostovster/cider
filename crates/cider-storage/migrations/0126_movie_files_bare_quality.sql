-- Every `movie_files.quality` stores its tier as the bare `QualityTier` word
-- (`WebDl1080p`), as `episode_files`, `episode_history` and `track_files` do,
-- where it stored the JSON-quoted serde form (`"WebDl1080p"`). Only a value
-- that is a JSON string is rewritten. The column stays `NOT NULL`, so a file
-- of no known tier keeps the word `Unknown`.
--
-- ROLLBACK: an older image refuses a database that records this version, and
-- reads only the quoted form. Restore the pre-upgrade snapshot, or, with
-- ciderd stopped, follow RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0126)"
-- through its 0126 steps, which quote every word again, then delete this
-- version; every movie file is kept.

UPDATE movie_files SET quality = json_extract(quality, '$')
WHERE json_valid(quality) AND json_type(quality) = 'text';
