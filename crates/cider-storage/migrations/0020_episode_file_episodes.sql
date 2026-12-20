-- Episode-file ↔ episode join — the many-to-many link that lets one imported
-- file back several episodes (a multi-episode release file) (Phase 5).
--
-- Each row links one `episode_file` to one `episode`. The composite
-- `PRIMARY KEY(episode_file_id, episode_id)` makes a (file, episode) pair
-- appear at most once and gives the join its lookup index. Both foreign keys
-- are ON DELETE CASCADE, so deleting either side removes the link rows (an
-- episode delete — itself cascaded from a season / series delete — clears its
-- links here; deleting a file clears its links too). The episode_file row
-- itself is NOT cascaded by deleting an episode: a file shared by other
-- episodes survives, and the import/delete pipeline reclaims a now-orphaned
-- file.

CREATE TABLE IF NOT EXISTS episode_file_episodes (
    episode_file_id INTEGER NOT NULL REFERENCES episode_files(id) ON DELETE CASCADE,
    episode_id      INTEGER NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    PRIMARY KEY (episode_file_id, episode_id)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_episode_file_episodes_episode
    ON episode_file_episodes (episode_id);
