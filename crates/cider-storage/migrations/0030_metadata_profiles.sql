-- Metadata profiles — the music-library policy that decides which release
-- types cider tracks for an artist (Phase 6 / Lidarr replacement).
--
-- `kind` is the `MetadataProfileKind::as_str()` storage-contract string
-- (`Standard`/`None`/`Compilations`); the repo parses it back, surfacing a
-- typed error on an unrecognised string rather than panicking.
-- `allowed_release_types` is a JSON array of the `ReleaseType` serde
-- discriminants (`"Album"`, `"Ep"`, …) the repo (de)serialises. `created_at`
-- is an i64 Unix-second timestamp.
--
-- A fresh database is seeded with three default profiles so the operator can
-- add an artist without first authoring one:
--   * "Standard" — every release type except `Other`.
--   * "None" — an empty allowed list (track the artist, grab nothing).
--   * "Compilations" — Standard's set, emphasising compilations.
-- The seed is idempotent on a fresh DB (this migration runs exactly once). The
-- discriminant strings byte-match the `ReleaseType` / `MetadataProfileKind`
-- serde forms, which the round-trip tests pin.

CREATE TABLE IF NOT EXISTS metadata_profiles (
    id                    INTEGER PRIMARY KEY,
    name                  TEXT    NOT NULL,
    kind                  TEXT    NOT NULL,
    allowed_release_types TEXT    NOT NULL,
    created_at            INTEGER NOT NULL
) STRICT;

INSERT INTO metadata_profiles (name, kind, allowed_release_types, created_at)
VALUES
    (
        'Standard',
        'Standard',
        '["Album","Ep","Single","Compilation","Live","Soundtrack"]',
        0
    ),
    (
        'None',
        'None',
        '[]',
        0
    ),
    (
        'Compilations',
        'Compilations',
        '["Album","Ep","Single","Compilation","Live","Soundtrack"]',
        0
    );
