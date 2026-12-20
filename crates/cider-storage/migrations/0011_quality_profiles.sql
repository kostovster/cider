-- Quality profiles — the editable grab/upgrade policy a movie scores against
-- (ADR 0009 §4, Phase 4). Persisted + full CRUD (SPEC 1.5).
--
-- `media_type` is the `MediaType::as_str()` storage-contract string. `allowed`
-- and `preferred_order` are JSON arrays of the `QualityTier` serde form; the
-- repo (de)serialises them, so adding a tier is a Rust enum change the
-- compiler checks, never a schema migration. `cutoff` is a single tier in the
-- same serde form. `upgrade_allowed` is an INTEGER bool.
--
-- A fresh database is seeded with one default "HD English" movies profile so
-- the operator can add a movie without first authoring a profile (SPEC 1.5).
-- The seed is idempotent on a fresh DB (this migration runs exactly once);
-- the tier strings are the `QualityTier` serde discriminants
-- (`"WebDl1080p"` etc.), best → worst in `preferred_order`.

CREATE TABLE IF NOT EXISTS quality_profiles (
    id              INTEGER PRIMARY KEY,
    name            TEXT    NOT NULL,
    media_type      TEXT    NOT NULL,
    allowed         TEXT    NOT NULL,
    preferred_order TEXT    NOT NULL,
    upgrade_allowed INTEGER NOT NULL,
    cutoff          TEXT    NOT NULL,
    created_at      INTEGER NOT NULL
) STRICT;

INSERT INTO quality_profiles
    (name, media_type, allowed, preferred_order, upgrade_allowed, cutoff, created_at)
VALUES (
    'HD English',
    'movies',
    '["WebDl1080p","BluRay1080p","WebDl720p","BluRay720p"]',
    '["WebDl1080p","BluRay1080p","WebDl720p","BluRay720p"]',
    1,
    '"WebDl1080p"',
    0
);
