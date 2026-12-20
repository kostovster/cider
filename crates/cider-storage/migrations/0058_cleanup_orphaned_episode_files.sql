-- Clear the episode_files rows orphaned by pre-0058 series deletes (#463).
--
-- `episode_files` carries no foreign key to anything (migration 0019 — one file
-- may back several episodes through the `episode_file_episodes` join), so the
-- series → seasons → episodes → link cascade never reached the file rows: a
-- deleted series left its exclusively-owned episode_files behind as orphans (12
-- in production). `SeriesRepo::delete` now sweeps them within the delete
-- transaction; this one-time cleanup clears the rows earlier deletes stranded.
--
-- Idempotent: a row is an orphan iff no `episode_file_episodes` link references
-- it, so re-running deletes nothing once the orphans are gone.

DELETE FROM episode_files WHERE id NOT IN (SELECT DISTINCT episode_file_id FROM episode_file_episodes);
