-- Correct the seeded metadata-profile release-type sets so the defaults are
-- meaningful. The 0030 seed gave both "Standard" and "Compilations" the full
-- set, which auto-monitored Singles and made "Compilations" redundant with
-- "Standard". Now: "Standard" monitors substantive releases (Album, EP, Live,
-- Soundtrack) but not Singles or Compilations; "Compilations" adds Compilation.
-- The JSON arrays must match the `ReleaseType` serde discriminants.
UPDATE metadata_profiles
   SET allowed_release_types = '["Album","Ep","Live","Soundtrack"]'
 WHERE name = 'Standard';

UPDATE metadata_profiles
   SET allowed_release_types = '["Album","Ep","Live","Soundtrack","Compilation"]'
 WHERE name = 'Compilations';
