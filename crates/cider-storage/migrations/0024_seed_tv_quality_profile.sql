-- Seed a default TV quality profile so the operator can add a series on a
-- fresh install without first authoring a profile (mirrors the movies seed in
-- 0011). `POST /api/series` requires a `quality_profile_id` whose profile has
-- `media_type = 'tv'`; migration 0011 only seeds a `'movies'` profile, so the
-- first series add on a fresh install would otherwise fail.
--
-- 0011 is frozen, so this is a separate migration. The column set, tier
-- strings, and config shape mirror the movies seed exactly, with
-- `media_type = 'tv'`. `id` is omitted so SQLite allocates the next free
-- INTEGER PRIMARY KEY rowid (it does not collide with any existing profile,
-- whether on a fresh DB or one that already has profiles).

INSERT INTO quality_profiles
    (name, media_type, allowed, preferred_order, upgrade_allowed, cutoff, created_at)
VALUES (
    'HD English',
    'tv',
    '["WebDl1080p","BluRay1080p","WebDl720p","BluRay720p"]',
    '["WebDl1080p","BluRay1080p","WebDl720p","BluRay720p"]',
    1,
    '"WebDl1080p"',
    0
);
