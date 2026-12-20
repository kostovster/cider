-- A seeded metadata profile "Albums only" (kind `AlbumsOnly`, allowed
-- `["Album"]`) becomes the default profile, every artist moves to it, and
-- every monitored album of a type it does not allow and holding no track file
-- is unmonitored.
--
-- `is_default` marks the one profile an add takes when none is named; the
-- partial unique index keeps at most one row marked. The column defaults to 0,
-- so an older image's profile insert still works. The row's `created_at` is 0,
-- as the 0030 seeds', so the profile list keeps the seeds ahead of the
-- operator's own. The unmonitor reads the allowed types from the inserted row.
-- An album holding a file, an Album and an unmonitored release keep their
-- flags; files on disk are untouched; no activity event is written, so a file
-- lost later monitors nothing again.
--
-- ROLLBACK: restore the pre-upgrade snapshot, which alone brings back the
-- albums this unmonitored. Or, with ciderd stopped, follow RUNBOOK.md "Soft
-- rollback to v0.50.0 (0100 to 0125)" through its 0125 steps, which give the
-- row the `Standard` kind an older image reads, drop the index and the column,
-- then delete this version; every artist stays on the "Albums only" row.

ALTER TABLE metadata_profiles
    ADD COLUMN is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1));

CREATE UNIQUE INDEX idx_metadata_profiles_one_default
    ON metadata_profiles (is_default) WHERE is_default = 1;

INSERT INTO metadata_profiles (name, kind, allowed_release_types, created_at, is_default)
VALUES ('Albums only', 'AlbumsOnly', '["Album"]', 0, 1);

UPDATE artists
   SET metadata_profile_id = (SELECT id FROM metadata_profiles WHERE is_default = 1);

UPDATE albums
   SET monitored = 0
 WHERE monitored = 1
   AND release_type NOT IN (
       SELECT allowed.value
         FROM metadata_profiles AS profile, json_each(profile.allowed_release_types) AS allowed
        WHERE profile.is_default = 1
   )
   AND NOT EXISTS (
       SELECT 1
         FROM tracks
         JOIN track_files ON track_files.track_id = tracks.id
        WHERE tracks.album_id = albums.id
   );
