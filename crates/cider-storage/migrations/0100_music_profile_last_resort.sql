-- Music profiles accept MP3 V0 as their last resort, and have no upgrades.
--
-- A music import never replaces a file, so `upgrade_allowed` meant nothing on a
-- music profile: every music profile is set off, and the API now refuses it on.
-- The seeded music profile (id 3) gains `Mp3_V0` when it lacks it; a profile an
-- operator made keeps the tiers they chose. Wherever a music profile lists
-- `Mp3_V0`, it moves to the end of `preferred_order`, the place the scorer's
-- last-resort rule gives it. Every step is a no-op when run again.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100)", which deletes this
-- version and keeps the profiles as they are.

UPDATE quality_profiles SET upgrade_allowed = 0 WHERE media_type = 'music';

UPDATE quality_profiles
SET allowed = json_insert(allowed, '$[#]', 'Mp3_V0')
WHERE id = 3
  AND media_type = 'music'
  AND NOT EXISTS (
      SELECT 1 FROM json_each(quality_profiles.allowed) WHERE value = 'Mp3_V0'
  );

UPDATE quality_profiles
SET preferred_order = json_insert(
        (SELECT json_group_array(value)
         FROM json_each(quality_profiles.preferred_order)
         WHERE value <> 'Mp3_V0'),
        '$[#]',
        'Mp3_V0'
    )
WHERE media_type = 'music'
  AND (
      id = 3
      OR EXISTS (
          SELECT 1 FROM json_each(quality_profiles.preferred_order) WHERE value = 'Mp3_V0'
      )
  );
